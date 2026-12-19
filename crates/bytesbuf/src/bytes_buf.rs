// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::any::type_name;
use core::mem::{self, MaybeUninit};
use core::num::NonZero;
use core::ptr::{self, NonNull};

use smallvec::SmallVec;
use std_alloc::alloc::{Allocator, Global};
use std_alloc::format;
#[cfg(not(any(test, feature = "std")))]
use std_alloc::string::ToString;
#[cfg(not(any(test, feature = "std")))]
use std_alloc::vec::Vec;

use crate::block::{BlockHandle, BlockSize, RawBlockHeader, allocate_span_builder, box_raw_owner, preferred_block_size_of};
use crate::memory_guard::MemoryGuard;
use crate::telemetry::BufferIdentity;
use crate::{BytesView, MAX_INLINE_SPANS, Span, SpanBuilder};

/// Minimum default alignment for standard allocations.
const DEFAULT_ALIGN: usize = 16;

/// Cap for geometric growth hints so streaming `put_*` / `io::Write` never over-allocates
/// unboundedly in a single step.
const MAX_GROWTH_STEP: usize = 65_536;

/// Assembles byte sequences, exposing them as [`BytesView`]s.
///
/// Parameterized by an [`Allocator`] `A` (defaulting to [`Global`]). For ZST allocators
/// such as [`Global`] or `rallocator::Rallocator<Snmalloc>`, `BytesBuf<A>` adds zero bytes
/// of overhead (232 bytes without `seismograph`).
///
/// Mutation is append-only and auto-growing: calling [`put_slice()`](Self::put_slice),
/// [`put_byte()`](Self::put_byte), or [`std::io::Write::write`] automatically reserves
/// capacity from the buffer's allocator when needed. Call [`reserve()`](Self::reserve),
/// [`reserve_contiguous()`](Self::reserve_contiguous), [`reserve_aligned()`](Self::reserve_aligned),
/// or [`reserve_in()`](Self::reserve_in) to pre-allocate capacity explicitly.
///
/// # Choosing a constructor
///
/// | Need | Constructor |
/// |------|-------------|
/// | Empty buffer (allocates on first write) | [`BytesBuf::new`] / [`BytesBuf::new_in`] |
/// | Pre-sized buffer | [`BytesBuf::with_capacity`] / [`BytesBuf::with_capacity_in`] |
/// | Sector-/DMA-aligned buffer | [`BytesBuf::with_capacity_aligned`] / [`BytesBuf::with_capacity_aligned_in`] |
/// | Copy bytes from a `&[u8]` | [`BytesBuf::from_slice`] / [`BytesBuf::from_slice_in`] |
/// | Wrap external/arena/pooled memory (`unsafe`) | [`BytesBuf::from_raw_owner_mut`] / [`BytesBuf::from_raw_header_mut`] |
///
/// # Example
///
/// ```
/// use bytesbuf::BytesBuf;
///
/// let mut buf = BytesBuf::with_capacity(64);
/// buf.put_slice(b"HDR\x00");
/// buf.put_u16_be(1);
/// buf.put_u32_be(42);
///
/// let message = buf.into_view();
/// assert_eq!(message.len(), 10);
/// ```
pub struct BytesBuf<A: Allocator + Clone + Send + 'static = Global> {
    identity: BufferIdentity,

    /// Frozen immutable spans at the front of the buffer (content order).
    frozen_spans: SmallVec<[Span; MAX_INLINE_SPANS]>,

    /// Writable span builders stored in reverse order so the logically first
    /// (potentially partially filled) builder is `.last()`.
    span_builders_reversed: SmallVec<[SpanBuilder; MAX_INLINE_SPANS]>,

    /// Total filled bytes (`frozen + unfrozen`).
    len: usize,

    /// Total bytes in `frozen_spans`.
    frozen: usize,

    /// Total remaining writable capacity across `span_builders_reversed`.
    available: usize,

    /// Allocator used for capacity growth.
    alloc: A,
}

#[track_caller]
// #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "boundary-unreachable", reason = "Exceeding usize::MAX total buffer capacity is unreachable on 64-bit test targets.")]
fn assert_capacity_within_bounds(len: usize, available: usize) {
    assert!(
        len.checked_add(available).is_some(),
        "buffer capacity cannot exceed usize::MAX (len={len}, available={available})"
    );
}

impl<A: Allocator + Clone + Send + 'static + Default> Default for BytesBuf<A> {
    #[inline]
    fn default() -> Self {
        Self::new_in(A::default())
    }
}

impl BytesBuf<Global> {
    /// Creates an empty buffer backed by [`Global`] without allocating.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self::new_in(Global)
    }

    /// Creates a [`Global`] buffer with reserved capacity.
    ///
    /// Reserves at least `capacity` bytes up front.
    #[must_use]
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self::with_capacity_in(capacity, Global)
    }

    /// Creates a [`Global`] buffer initialized with a copy of `bytes`.
    ///
    /// Allocates a block of at least `bytes.len()` bytes (rounded up to the allocator
    /// size class; no allocation when `bytes` is empty) and copies `bytes` into it.
    /// Call [`.into_view()`](Self::into_view) to freeze the buffer into a [`BytesView`].
    #[must_use]
    #[inline]
    pub fn from_slice(bytes: &[u8]) -> Self {
        Self::from_slice_in(bytes, Global)
    }

    /// Creates an aligned [`Global`] buffer with reserved capacity.
    ///
    /// Reserves at least `capacity` bytes starting at an address aligned to `align`
    /// (must be a power of two).
    #[must_use]
    #[inline]
    pub fn with_capacity_aligned(capacity: usize, align: usize) -> Self {
        Self::with_capacity_aligned_in(capacity, align, Global)
    }

    /// Creates a writable buffer over externally owned memory.
    ///
    /// Exposes `[ptr, ptr + len)` kept alive by `owner` (which need only be `Send + 'static`,
    /// not `Sync`). Subsequent capacity growth (if any) uses [`Global`].
    ///
    /// # Safety
    ///
    /// - `[ptr, ptr + len)` must remain valid for exclusive mutable access until `owner` is dropped.
    /// - Moving `owner` into a heap `Box` must not invalidate `ptr` (e.g. `owner` owns a heap/arena
    ///   backing buffer, NOT an inline array whose address moved with `owner`).
    #[must_use]
    pub unsafe fn from_raw_owner_mut<T: Send + 'static>(owner: T, ptr: NonNull<u8>, len: usize) -> Self {
        // SAFETY: Forwarding caller contract to `from_raw_owner_mut_in`.
        unsafe { Self::from_raw_owner_mut_in(owner, ptr, len, Global) }
    }

    /// Creates a writable buffer backed by a [`RawBlockHeader`].
    ///
    /// Exposes `[ptr, ptr + len)` governed by an intrusive [`RawBlockHeader`] with
    /// reference count initialized to `1`. Subsequent capacity growth (if any) uses [`Global`].
    ///
    /// # Safety
    ///
    /// - `header` must point to a valid [`RawBlockHeader`] whose refcount is `1` and whose
    ///   `release` callback remains valid until invoked on final drop.
    /// - `[ptr, ptr + len)` must remain valid for exclusive mutable access until `release` runs.
    #[must_use]
    pub unsafe fn from_raw_header_mut(header: NonNull<RawBlockHeader>, ptr: NonNull<u8>, len: usize) -> Self {
        // SAFETY: Forwarding caller contract to `from_raw_header_mut_in`.
        unsafe { Self::from_raw_header_mut_in(header, ptr, len, Global) }
    }
}

impl<A: Allocator + Clone + Send + 'static> BytesBuf<A> {
    /// Creates an empty buffer using `alloc` without allocating.
    #[must_use]
    #[inline]
    pub const fn new_in(alloc: A) -> Self {
        Self {
            identity: BufferIdentity::new(),
            frozen_spans: SmallVec::new_const(),
            span_builders_reversed: SmallVec::new_const(),
            len: 0,
            frozen: 0,
            available: 0,
            alloc,
        }
    }

    /// Creates a buffer using `alloc` with reserved capacity.
    ///
    /// Reserves at least `capacity` bytes up front.
    #[must_use]
    #[inline]
    pub fn with_capacity_in(capacity: usize, alloc: A) -> Self {
        Self::with_capacity_with_max_span_in::<{ BlockSize::MAX }>(capacity, alloc)
    }

    /// Creates a buffer using `alloc` initialized with a copy of `bytes`.
    ///
    /// Allocates a block of at least `bytes.len()` bytes from `alloc` (no allocation
    /// when `bytes` is empty) and copies `bytes` into it. Call [`.into_view()`](Self::into_view)
    /// to freeze the buffer into a [`BytesView`].
    #[must_use]
    #[inline]
    pub fn from_slice_in(bytes: &[u8], alloc: A) -> Self {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "with_capacity_in(0, alloc) also returns Self::new_in(alloc) without allocating.")]
        if bytes.is_empty() {
            return Self::new_in(alloc);
        }
        let mut buf = Self::with_capacity_in(bytes.len(), alloc);
        buf.put_slice(bytes);
        buf
    }

    #[inline]
    fn with_capacity_with_max_span_in<const MAX_SPAN: BlockSize>(capacity: usize, alloc: A) -> Self {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "NonZero::new(0) is None and falls through to buf.reserve(0), which returns immediately without allocating.")]
        if capacity == 0 {
            return Self::new_in(alloc);
        }
        // #[gamma::skip(fallback.unwrap_or_to_default, expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "Clamping single span capacity at BlockSize::MAX (4 GiB) is unreachable in tests, and fallback defaults to buf.reserve.")]
        let max_span = (MAX_SPAN as usize).min(preferred_block_size_of(&alloc).unwrap_or(BlockSize::MAX as usize));
        // #[gamma::skip(relational.le_to_lt, expr.increment, tag = "optimization", reason = "Single-span fast path falls back to buf.reserve with identical observable semantics.")]
        if capacity <= max_span
            && let Ok(cap_u32) = BlockSize::try_from(capacity)
            && let Some(cap_nz) = NonZero::new(cap_u32)
        {
            let builder = allocate_span_builder(cap_nz, DEFAULT_ALIGN, &alloc);
            let available = builder.remaining_capacity();
            let mut builders = SmallVec::new_const();
            builders.push(builder);
            return Self {
                identity: BufferIdentity::new(),
                frozen_spans: SmallVec::new_const(),
                span_builders_reversed: builders,
                len: 0,
                frozen: 0,
                available,
                alloc,
            };
        }
        let mut buf = Self::new_in(alloc);
        buf.reserve(capacity);
        buf
    }

    /// Creates an aligned buffer using `alloc` with capacity.
    ///
    /// Reserves at least `capacity` bytes aligned to `align` (must be a power of two).
    ///
    /// # Panics
    ///
    /// Panics if `align` is not a power of two or `capacity > u32::MAX`.
    #[must_use]
    #[inline]
    pub fn with_capacity_aligned_in(capacity: usize, align: usize, alloc: A) -> Self {
        let mut buf = Self::new_in(alloc);
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, tag = "equivalent", reason = "reserve_aligned(0, align) validates align.is_power_of_two() and returns without allocating.")]
        if capacity > 0 {
            // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Allocating at least capacity bytes satisfies the with_capacity_aligned_in contract.")]
            buf.reserve_aligned(capacity, align);
        } else {
            assert!(align.is_power_of_two(), "alignment must be a power of two (got {align})");
        }
        buf
    }

    /// Creates a writable buffer over externally owned memory.
    ///
    /// Exposes `[ptr, ptr + len)` kept alive by `owner`, using `alloc` for any
    /// subsequent capacity growth.
    ///
    /// # Safety
    ///
    /// - `[ptr, ptr + len)` must remain valid for exclusive mutable access until `owner` is dropped.
    /// - Moving `owner` into a heap `Box` must not invalidate `ptr`.
    #[must_use]
    pub unsafe fn from_raw_owner_mut_in<T: Send + 'static>(owner: T, ptr: NonNull<u8>, len: usize, alloc: A) -> Self {
        if len == 0 {
            drop(owner);
            return Self::new_in(alloc);
        }
        let handle = box_raw_owner(owner);
        // SAFETY: Caller guarantees exclusive writable access to `[ptr, ptr + len)` until `owner` drops.
        unsafe { Self::from_handle_region_in(handle, ptr, len, alloc) }
    }

    /// Creates a writable buffer backed by a [`RawBlockHeader`].
    ///
    /// Exposes `[ptr, ptr + len)` governed by an intrusive [`RawBlockHeader`], using
    /// `alloc` for any subsequent capacity growth.
    ///
    /// # Safety
    ///
    /// - `header` must point to a valid [`RawBlockHeader`] with refcount `1`.
    /// - `[ptr, ptr + len)` must remain valid for exclusive mutable access until `release` runs.
    #[must_use]
    pub unsafe fn from_raw_header_mut_in(header: NonNull<RawBlockHeader>, ptr: NonNull<u8>, len: usize, alloc: A) -> Self {
        // SAFETY: Caller guarantees `header` is a valid aligned `RawBlockHeader` with refcount 1.
        let handle = unsafe { BlockHandle::from_raw_header(header) };
        if len == 0 {
            drop(handle);
            return Self::new_in(alloc);
        }
        // SAFETY: Caller guarantees exclusive writable access to `[ptr, ptr + len)` until `handle` drops.
        unsafe { Self::from_handle_region_in(handle, ptr, len, alloc) }
    }

    #[inline]
    unsafe fn from_handle_region_in(handle: BlockHandle, ptr: NonNull<u8>, len: usize, alloc: A) -> Self {
        // SAFETY: Forwarding caller contract for `[ptr, ptr + len)`.
        unsafe { Self::from_handle_region_with_limit::<{ BlockSize::MAX }>(handle, ptr, len, alloc) }
    }

    #[inline]
    unsafe fn from_handle_region_with_limit<const MAX_CHUNK: BlockSize>(
        handle: BlockHandle,
        ptr: NonNull<u8>,
        len: usize,
        alloc: A,
    ) -> Self {
        // #[gamma::skip(relational.le_to_lt, expr.increment, tag = "optimization", reason = "Single-chunk fast path falls through to the chunking loop producing an identical span builder.")]
        if len <= MAX_CHUNK as usize
            && let Ok(len_u32) = BlockSize::try_from(len)
        {
            let len_nz = NonZero::new(len_u32).expect("len > 0");
            let mut builders: SmallVec<[SpanBuilder; MAX_INLINE_SPANS]> = SmallVec::new_const();
            // SAFETY: Caller guarantees exclusive writable access to `[ptr, ptr + len)` until `handle` drops.
            builders.push(unsafe { SpanBuilder::new(ptr.cast::<MaybeUninit<u8>>(), len_nz, handle) });
            return Self {
                identity: BufferIdentity::new(),
                frozen_spans: SmallVec::new_const(),
                span_builders_reversed: builders,
                len: 0,
                frozen: 0,
                available: len,
                alloc,
            };
        }

        let mut builders: SmallVec<[SpanBuilder; MAX_INLINE_SPANS]> = SmallVec::new_const();
        let mut offset = 0usize;
        let mut remaining = len;

        while remaining > 0 {
            let chunk = remaining.min(MAX_CHUNK as usize);
            #[expect(clippy::cast_possible_truncation, reason = "clamped to MAX_CHUNK <= BlockSize::MAX above")]
            let chunk_nz = NonZero::new(chunk as BlockSize).expect("remaining > 0");
            // SAFETY: `offset + chunk <= len` stays within `[ptr, ptr + len)`.
            let chunk_ptr = unsafe { ptr.add(offset) }.cast::<MaybeUninit<u8>>();
            // SAFETY: Disjoint sub-region `[offset, offset + chunk)` of caller's exclusive buffer.
            builders.push(unsafe { SpanBuilder::new(chunk_ptr, chunk_nz, handle.clone()) });
            offset += chunk;
            // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, tag = "oom", reason = "Not decrementing remaining causes an unbounded allocation loop and OOM.")]
            remaining -= chunk;
        }
        drop(handle);
        builders.reverse();

        Self {
            identity: BufferIdentity::new(),
            frozen_spans: SmallVec::new_const(),
            span_builders_reversed: builders,
            len: 0,
            frozen: 0,
            available: len,
            alloc,
        }
    }

    /// Returns a reference to the allocator backing this buffer.
    #[must_use]
    #[inline]
    pub const fn allocator(&self) -> &A {
        &self.alloc
    }

    /// Replaces this buffer's allocator zero-copy.
    ///
    /// Returns `(updated_buf, previous_alloc)` with zero copies, zero allocations, and
    /// zero atomics. Existing filled spans and unfilled capacity remain intact because
    /// individual spans carry their own type-erased block handles.
    #[must_use]
    #[inline]
    pub fn swap_allocator<B: Allocator + Clone + Send + 'static>(self, new_alloc: B) -> (BytesBuf<B>, A) {
        let Self {
            identity,
            frozen_spans,
            span_builders_reversed,
            len,
            frozen,
            available,
            alloc,
        } = self;
        (
            BytesBuf {
                identity,
                frozen_spans,
                span_builders_reversed,
                len,
                frozen,
                available,
                alloc: new_alloc,
            },
            alloc,
        )
    }

    /// Reserves at least `additional` bytes of writable capacity.
    ///
    /// Ensures [`remaining_capacity()`](Self::remaining_capacity) is at least `additional`,
    /// allocating from this buffer's own allocator if needed.
    ///
    /// # Panics
    ///
    /// Panics if total buffer capacity would exceed `usize::MAX`.
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "When additional == self.available, deficit is 0 so reserve_deficit_fields performs zero allocations.")]
        if additional <= self.available {
            return;
        }
        // #[gamma::skip(arith.sub_to_add, tag = "non-contractual", reason = "Over-allocating spare capacity satisfies the at-least-additional contract.")]
        let deficit = additional - self.available;
        // #[gamma::skip(literal.bool_flip, tag = "non-contractual", reason = "Exact vs geometric growth sizing is an internal allocation tuning choice.")]
        Self::reserve_deficit_fields(
            &mut self.span_builders_reversed,
            &mut self.available,
            self.len,
            deficit,
            DEFAULT_ALIGN,
            &self.alloc,
            false,
        );
    }

    /// Reserves at least `min_contiguous` contiguous bytes.
    ///
    /// Ensures [`first_unfilled_slice()`](Self::first_unfilled_slice) has at least
    /// `min_contiguous` bytes available, allocating from this buffer's own allocator if needed.
    ///
    /// # Panics
    ///
    /// Panics if `min_contiguous > u32::MAX` or total buffer capacity would exceed `usize::MAX`.
    #[inline]
    pub fn reserve_contiguous(&mut self, min_contiguous: usize) {
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "first_unfilled_len() is always >= 0, so min_contiguous == 0 is subsumed by the >= check.")]
        if min_contiguous == 0 || self.first_unfilled_len() >= min_contiguous {
            return;
        }
        // #[gamma::skip(expr.decrement, expr.increment, tag = "non-contractual", reason = "Block rounding provides at least min_contiguous bytes for +-1 on the block request.")]
        let cap_u32 = BlockSize::try_from(min_contiguous).expect("reserve_contiguous requires min_contiguous <= u32::MAX");
        let cap_nz = NonZero::new(cap_u32).expect("checked nonzero above");
        let builder = allocate_span_builder(cap_nz, DEFAULT_ALIGN, &self.alloc);
        self.push_front_builder(builder);
    }

    /// Reserves contiguous writable bytes aligned to `align`.
    ///
    /// Ensures [`first_unfilled_slice()`](Self::first_unfilled_slice) has at least `min_bytes`
    /// contiguous bytes starting at an address aligned to `align` (must be a power of two),
    /// allocating from this buffer's own allocator if needed.
    ///
    /// # Panics
    ///
    /// Panics if `align` is not a power of two, `min_bytes > u32::MAX`, or total buffer
    /// capacity would exceed `usize::MAX`.
    #[inline]
    pub fn reserve_aligned(&mut self, min_bytes: usize, align: usize) {
        assert!(align.is_power_of_two(), "alignment must be a power of two (got {align})");
        if min_bytes == 0 {
            return;
        }
        if let Some(last) = self.span_builders_reversed.last_mut() {
            let slice = last.unfilled_slice_mut();
            if slice.len() >= min_bytes && (slice.as_ptr().addr() & (align - 1)) == 0 {
                return;
            }
        }
        // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Allocating at least min_bytes bytes satisfies the reserve_aligned contract.")]
        let cap_u32 = BlockSize::try_from(min_bytes).expect("reserve_aligned requires min_bytes <= u32::MAX");
        let cap_nz = NonZero::new(cap_u32).expect("checked nonzero above");
        let builder = allocate_span_builder(cap_nz, align, &self.alloc);
        self.push_front_builder(builder);
    }

    /// Reserves at least `additional` writable bytes using `alloc`.
    ///
    /// Ensures [`remaining_capacity()`](Self::remaining_capacity) is at least `additional`,
    /// allocating any missing capacity from `alloc` (without requiring `alloc` to match `A`).
    /// This allows I/O transports to grow a caller's `BytesBuf<Global>` directly from a
    /// registered slab pool without changing the buffer's type.
    ///
    /// # Panics
    ///
    /// Panics if total buffer capacity would exceed `usize::MAX`.
    #[inline]
    pub fn reserve_in<B: Allocator + Clone + Send + 'static>(&mut self, additional: usize, alloc: &B) {
        // #[gamma::skip(cond.always_false, relational.le_to_lt, tag = "equivalent", reason = "When additional <= self.available, deficit is 0 (or saturates) and reserve_deficit_fields allocates nothing when additional == available; additional < available is guarded by callers.")]
        if additional <= self.available {
            return;
        }
        // #[gamma::skip(arith.sub_to_add, tag = "non-contractual", reason = "Over-allocating spare capacity satisfies the at-least-additional contract.")]
        let deficit = additional - self.available;
        // #[gamma::skip(expr.decrement, expr.increment, literal.bool_flip, tag = "non-contractual", reason = "Block rounding and geometric flag are internal allocation sizing choices.")]
        Self::reserve_deficit_fields(
            &mut self.span_builders_reversed,
            &mut self.available,
            self.len,
            deficit,
            DEFAULT_ALIGN,
            alloc,
            false,
        );
    }

    #[inline]
    fn first_unfilled_len(&self) -> usize {
        self.span_builders_reversed.last().map_or(0, SpanBuilder::remaining_capacity)
    }

    /// Freezes any partially filled bytes in the current front builder and places `builder`
    /// as the new logical front (`.last()` of `span_builders_reversed`).
    fn push_front_builder(&mut self, builder: SpanBuilder) {
        let added = builder.remaining_capacity();
        let new_available = self.available.checked_add(added).expect("buffer capacity cannot exceed usize::MAX");
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "boundary-unreachable", reason = "Exceeding usize::MAX total capacity is unreachable in tests.")]
        assert_capacity_within_bounds(self.len, new_available);

        if let Some(unfrozen) = self.span_builders_reversed.last().and_then(|b| NonZero::new(b.len())) {
            self.freeze_from_first(unfrozen);
        }
        self.available = new_available;
        self.span_builders_reversed.push(builder);
    }

    #[cold]
    // #[gamma::skip(parameter.default_shadow, tag = "non-contractual", reason = "len and geometric only influence internal growth sizing and unreachable usize::MAX bounds check.")]
    fn reserve_deficit_fields<B: Allocator + Clone + Send + 'static>(
        span_builders_reversed: &mut SmallVec<[SpanBuilder; MAX_INLINE_SPANS]>,
        available: &mut usize,
        len: usize,
        deficit: usize,
        align: usize,
        alloc: &B,
        geometric: bool,
    ) {
        let cap = len.wrapping_add(*available);
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.gt_to_ge, relational.gt_to_lt, literal.int_increment, iter.max_to_min, iter.min_to_max, expr.decrement, expr.increment, tag = "non-contractual", reason = "Geometric growth step sizing is an internal allocation tuning heuristic.")]
        let mut target = if geometric && cap > 0 {
            deficit.max(cap.min(MAX_GROWTH_STEP))
        } else {
            deficit
        };

        // #[gamma::skip(expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "Clamping single span capacity at BlockSize::MAX (4 GiB) is unreachable in tests.")]
        let max_span = preferred_block_size_of(alloc).map_or(BlockSize::MAX as usize, |limit| limit.min(BlockSize::MAX as usize));
        let mut new_builders: SmallVec<[SpanBuilder; 4]> = SmallVec::new_const();
        let mut added = 0usize;

        // #[gamma::skip(literal.int_increment, tag = "non-contractual", reason = "Single-block allocations round up to >= 1 KiB so target never finishes at exactly 1 unless capped.")]
        while target > 0 {
            let chunk = target.min(max_span);
            #[expect(clippy::cast_possible_truncation, reason = "clamped to BlockSize::MAX above")]
            let chunk_nz = NonZero::new(chunk as BlockSize).expect("target > 0");
            let builder = allocate_span_builder(chunk_nz, align, alloc);
            let got = builder.remaining_capacity();
            added = added.checked_add(got).expect("buffer capacity cannot exceed usize::MAX");
            new_builders.push(builder);
            // #[gamma::skip(stmt.delete_assign, tag = "oom", reason = "Not decrementing target causes an unbounded allocation loop and OOM.")]
            target = target.saturating_sub(got);
        }

        let new_available = available.checked_add(added).expect("buffer capacity cannot exceed usize::MAX");
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, expr.increment, tag = "boundary-unreachable", reason = "Exceeding usize::MAX total capacity is unreachable in tests.")]
        assert_capacity_within_bounds(len, new_available);
        *available = new_available;

        // Place new spare builders at index 0 (logically after existing builders).
        span_builders_reversed.insert_many(0, new_builders);
    }

    /// Auto-grows for streaming `put_*` / `io::Write` with bounded geometric growth.
    #[cold]
    pub(crate) fn grow_for_write(&mut self, needed: usize) {
        debug_assert!(needed > self.available);
        // Start streaming auto-growth at >= 1 KiB so repeated small `put_*` calls do not
        // fragment into sub-kilobyte spans.
        // #[gamma::skip(arith.sub_to_add, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "non-contractual", reason = "The 1 KiB minimum streaming growth step is an internal allocation sizing heuristic.")]
        let deficit = (needed - self.available).max(1024);
        // #[gamma::skip(literal.bool_flip, tag = "non-contractual", reason = "Geometric growth flag is an internal allocation sizing heuristic.")]
        Self::reserve_deficit_fields(
            &mut self.span_builders_reversed,
            &mut self.available,
            self.len,
            deficit,
            DEFAULT_ALIGN,
            &self.alloc,
            true,
        );
    }

    /// Appends the contents of an existing [`BytesView`] zero-copy.
    pub(crate) fn append(&mut self, bytes: BytesView) {
        if bytes.is_empty() {
            return;
        }

        let bytes_len = bytes.len();
        let new_len = self.len.checked_add(bytes_len).expect("buffer capacity cannot exceed usize::MAX");
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "boundary-unreachable", reason = "Exceeding usize::MAX total capacity is unreachable in tests.")]
        assert_capacity_within_bounds(new_len, self.available);

        let transferred_identity = if self.is_empty() {
            bytes.take_identity()
        } else {
            BufferIdentity::empty_transfer()
        };

        if let Some(total_unfrozen) = NonZero::new(self.span_builders_reversed.last().map_or(0, SpanBuilder::len)) {
            self.freeze_from_first(total_unfrozen);
            debug_assert_eq!(self.span_builders_reversed.last().map_or(0, SpanBuilder::len), 0);
        }

        self.len = new_len;
        self.frozen = self.frozen.wrapping_add(bytes_len);
        self.frozen_spans.extend(bytes.into_spans_reversed().into_iter().rev());
        self.identity.replace(transferred_identity);
    }

    /// Fast path for small writes fitting completely inside the first unfilled slice.
    #[inline]
    // #[gamma::skip(fn_value.bool_false, tag = "optimization", reason = "Returning false delegates to put_slice_slow which performs the identical write.")]
    pub(crate) fn put_small(&mut self, src: &[u8]) -> bool {
        if let Some(builder) = self.span_builders_reversed.last_mut() {
            let dst = builder.unfilled_slice_mut();
            // #[gamma::skip(cond.always_false, relational.ge_to_gt, tag = "optimization", reason = "Declining the fast path delegates to put_slice_slow with identical behavior.")]
            if dst.len() >= src.len() {
                // SAFETY: `dst` has at least `src.len()` writable bytes.
                unsafe {
                    ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr().cast::<u8>(), src.len());
                }
                // SAFETY: We just initialized `src.len()` bytes at the start of `dst`.
                unsafe {
                    builder.advance(src.len());
                }
                let is_full = builder.remaining_capacity() == 0;
                self.len = self.len.checked_add(src.len()).expect("buffer capacity bounded by virtual memory");
                self.available = self.available.checked_sub(src.len()).expect("guarded by dst.len() >= src.len()");

                if is_full {
                    self.freeze_full_first_builder();
                }
                return true;
            }
        }
        false
    }

    /// Moves a completely filled front builder into `frozen_spans` with ZERO atomic operations.
    #[inline]
    fn freeze_full_first_builder(&mut self) {
        let builder = self
            .span_builders_reversed
            .pop()
            .expect("caller verified front builder exists and is full");
        debug_assert_eq!(builder.remaining_capacity(), 0);
        let len = builder.len() as usize;
        debug_assert!(len > 0);
        self.frozen_spans.push(builder.into_span());
        self.frozen = self.frozen.checked_add(len).expect("buffer capacity bounded by virtual memory");
    }

    /// Converts this buffer into a [`BytesView`] zero-copy.
    ///
    /// Covers all filled bytes by moving the final span builder by value with
    /// **zero atomic reference-count operations**. Any remaining unfilled capacity is dropped.
    #[must_use]
    #[inline]
    pub fn into_view(mut self) -> BytesView {
        // #[gamma::skip(cond.always_false, tag = "optimization", reason = "Empty buffers produce an identical empty BytesView on the general path.")]
        if self.len == 0 {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "BytesView::default delegates to BytesView::new.")]
            return BytesView::new();
        }

        // Fast path: 99% of single-chunk buffers have no frozen spans and one active builder.
        // #[gamma::skip(logical.and_remove_right, relational.eq_to_ne, literal.int_decrement, literal.int_increment, tag = "optimization", reason = "Single-builder fast path falls back to the general path producing an identical BytesView.")]
        if self.frozen_spans.is_empty()
            && self.span_builders_reversed.len() == 1
            && let Some(last) = self.span_builders_reversed.pop()
        {
            let mut spans_reversed = SmallVec::new_const();
            spans_reversed.push(last.into_span());
            let view = BytesView::from_spans_reversed_with_len(spans_reversed, self.len);
            view.replace_identity(self.identity.take());
            return view;
        }

        // Move any partially filled front builder straight into `frozen_spans` (0 atomics!).
        if let Some(last) = self.span_builders_reversed.pop()
            && !last.is_empty()
        {
            self.frozen_spans.push(last.into_span());
        }

        // `frozen_spans` is in content order; reverse in-place for `BytesView`'s reversed storage.
        let mut spans_reversed = self.frozen_spans;
        spans_reversed.reverse();

        let view = BytesView::from_spans_reversed_with_len(spans_reversed, self.len);
        view.replace_identity(self.identity.take());
        view
    }

    /// Peeks at all filled bytes without consuming them.
    #[must_use]
    pub fn peek(&self) -> BytesView {
        let mut result_spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::new();

        if let Some(first_builder) = self.span_builders_reversed.last() {
            let span = first_builder.peek();
            if !span.is_empty() {
                result_spans_reversed.push(span);
            }
        }

        result_spans_reversed.extend(self.frozen_spans.iter().rev().cloned());
        BytesView::from_spans_reversed(result_spans_reversed)
    }

    /// Number of filled bytes currently in the buffer.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        #[cfg(debug_assertions)]
        debug_assert_eq!(self.len, self.calculate_len());
        self.len
    }

    #[cfg(debug_assertions)]
    fn calculate_len(&self) -> usize {
        let frozen_len = self.frozen_spans.iter().map(|x| x.len() as usize).sum::<usize>();
        let unfrozen_len = self.span_builders_reversed.last().map_or(0, SpanBuilder::len) as usize;
        frozen_len.wrapping_add(unfrozen_len)
    }

    /// Whether the buffer currently holds zero filled bytes.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total capacity (`len() + remaining_capacity()`).
    #[must_use]
    #[inline]
    pub fn capacity(&self) -> usize {
        self.len.wrapping_add(self.available)
    }

    /// Remaining writable bytes before allocating more memory.
    #[must_use]
    #[inline]
    pub fn remaining_capacity(&self) -> usize {
        debug_assert_eq!(
            self.available,
            self.span_builders_reversed
                .iter()
                .map(SpanBuilder::remaining_capacity)
                .sum::<usize>()
        );
        debug_assert!(self.span_builders_reversed.iter().all(|b| b.remaining_capacity() > 0));
        self.available
    }

    /// Consumes `len` bytes from the front of the buffer.
    ///
    /// # Panics
    ///
    /// Panics if `len > self.len()`. Use [`consume_checked()`](Self::consume_checked)
    /// for a fallible alternative.
    pub fn consume(&mut self, len: usize) -> BytesView {
        self.consume_checked(len)
            .expect("attempted to consume more bytes than available in buffer")
    }

    /// Consumes `len` bytes from the front, returning `None` if short.
    ///
    /// Returns `None` if `len > self.len()`.
    #[expect(clippy::missing_panics_doc, reason = "only unreachable internal invariant panics")]
    pub fn consume_checked(&mut self, len: usize) -> Option<BytesView> {
        if len > self.len() {
            return None;
        }
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Falling through with len == 0 detaches zero spans and returns an identical empty BytesView.")]
        if len == 0 {
            return Some(BytesView::new());
        }

        self.ensure_frozen(len);
        let manifest = self.prepare_consume(len);

        let mut result_spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::with_capacity(manifest.required_spans_capacity());

        if manifest.consume_partial_span_bytes != 0 {
            let partial = self
                .frozen_spans
                .get_mut(manifest.detach_complete_frozen_spans)
                .expect("guarded by ensure_frozen()");

            let take = partial.slice(0..manifest.consume_partial_span_bytes);
            result_spans_reversed.push(take);

            // SAFETY: `consume_partial_span_bytes < partial.len()`.
            unsafe { partial.advance(manifest.consume_partial_span_bytes as usize) };
        }

        result_spans_reversed.extend(self.frozen_spans.drain(..manifest.detach_complete_frozen_spans).rev());

        self.len = self.len.wrapping_sub(len);
        self.frozen = self.frozen.wrapping_sub(len);

        let result = BytesView::from_spans_reversed_with_len(result_spans_reversed, len);
        result.replace_identity(self.identity.take());
        Some(result)
    }

    fn prepare_consume(&self, mut len: usize) -> ConsumeManifest {
        debug_assert!(len <= self.frozen);
        let mut detach_complete_frozen_spans: usize = 0;

        for span in &self.frozen_spans {
            let span_len = span.len();
            if span_len as usize > len {
                break;
            }
            detach_complete_frozen_spans = detach_complete_frozen_spans.wrapping_add(1);
            len = len.checked_sub(span_len as usize).expect("guarded by <= check");
        }

        ConsumeManifest {
            detach_complete_frozen_spans,
            consume_partial_span_bytes: len.try_into().expect("remaining partial bytes always fit in BlockSize"),
        }
    }

    /// Consumes all filled bytes, keeping remaining capacity.
    pub fn consume_all(&mut self) -> BytesView {
        // SAFETY: `self.len()` is always in bounds.
        unsafe { self.consume_checked(self.len()).unwrap_unchecked() }
    }

    /// Splits off `count` bytes of remaining writable capacity.
    ///
    /// Returns a new buffer sharing a clone of this buffer's allocator.
    ///
    /// # Panics
    ///
    /// Panics if `count > self.remaining_capacity()`. Use
    /// [`split_off_remaining_checked()`](Self::split_off_remaining_checked) for a fallible alternative.
    #[must_use]
    pub fn split_off_remaining(&mut self, count: usize) -> Self {
        self.split_off_remaining_checked(count)
            .expect("attempted to split off more remaining capacity than available in buffer")
    }

    /// Splits off `count` remaining bytes, or returns `None`.
    ///
    /// Returns `None` if `count > self.remaining_capacity()`.
    #[must_use]
    #[expect(clippy::missing_panics_doc, reason = "only unreachable internal invariant panics")]
    pub fn split_off_remaining_checked(&mut self, count: usize) -> Option<Self> {
        if count > self.remaining_capacity() {
            return None;
        }
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Falling through with count == 0 drains zero builders and returns an identical empty BytesBuf.")]
        if count == 0 {
            return Some(Self::new_in(self.alloc.clone()));
        }

        let mut result_builders: SmallVec<[SpanBuilder; MAX_INLINE_SPANS]> = SmallVec::new();
        let mut remaining = count;
        let mut whole_to_take = 0usize;

        for span_builder in &self.span_builders_reversed {
            if !span_builder.is_empty() {
                // #[gamma::skip(loop.break_to_continue, tag = "equivalent", reason = "Only the final logical front builder (.last()) can be non-empty, so continue ends the loop identically to break.")]
                break;
            }
            let cap = span_builder.remaining_capacity();
            if cap > remaining {
                break;
            }
            remaining = remaining.wrapping_sub(cap);
            whole_to_take = whole_to_take.wrapping_add(1);
        }

        result_builders.extend(self.span_builders_reversed.drain(..whole_to_take));

        let drained_front_builder = if remaining > 0 {
            let span_builder = self
                .span_builders_reversed
                .first_mut()
                .expect("remaining_capacity check guarantees a builder is available");
            let remaining_bs: BlockSize = remaining.try_into().expect("remaining fits inside a single span builder");
            let split_count = NonZero::new(remaining_bs).expect("remaining > 0");
            result_builders.push(span_builder.split_off_available(split_count));
            span_builder.remaining_capacity() == 0
        } else {
            false
        };

        self.available = self.available.checked_sub(count).expect("guarded by bounds check");

        if drained_front_builder {
            debug_assert_eq!(self.span_builders_reversed.len(), 1);
            self.freeze_full_first_builder();
        }

        Some(Self {
            identity: BufferIdentity::new(),
            frozen_spans: SmallVec::new_const(),
            span_builders_reversed: result_builders,
            len: 0,
            frozen: 0,
            available: count,
            alloc: self.alloc.clone(),
        })
    }

    fn freeze_from_first(&mut self, len: NonZero<BlockSize>) {
        let span_builder = self
            .span_builders_reversed
            .last_mut()
            .expect("there must be at least one span builder to freeze bytes");
        debug_assert!(len.get() <= span_builder.len());
        debug_assert!(span_builder.remaining_capacity() > 0);

        let span = span_builder.consume(len);
        self.frozen_spans.push(span);

        self.frozen = self
            .frozen
            .checked_add(len.get() as usize)
            .expect("buffer capacity bounded by virtual memory");
    }

    fn ensure_frozen(&mut self, len: usize) {
        let must_freeze_bytes: BlockSize = len
            .saturating_sub(self.frozen)
            .try_into()
            .expect("requested freeze exceeds single block");

        if let Some(must_freeze) = NonZero::new(must_freeze_bytes) {
            self.freeze_from_first(must_freeze);
        }
    }

    /// Returns the first slice of unfilled writable capacity.
    ///
    /// Returns `&mut []` if no unfilled capacity is available.
    #[inline]
    pub fn first_unfilled_slice(&mut self) -> &mut [MaybeUninit<u8>] {
        if let Some(last) = self.span_builders_reversed.last_mut() {
            last.unfilled_slice_mut()
        } else {
            &mut []
        }
    }

    /// Marks `count` leading unfilled bytes as initialized.
    ///
    /// Signals that `count` bytes at the start of [`first_unfilled_slice()`](Self::first_unfilled_slice)
    /// have been initialized.
    ///
    /// # Safety
    ///
    /// `count <= self.first_unfilled_slice().len()` and those `count` bytes must have been initialized.
    #[expect(clippy::missing_panics_doc, reason = "only unreachable internal invariant panics")]
    #[inline]
    pub unsafe fn advance(&mut self, count: usize) {
        if count == 0 {
            return;
        }

        debug_assert!(count <= self.span_builders_reversed.last().map_or(0, SpanBuilder::remaining_capacity));

        let span_builder = self
            .span_builders_reversed
            .last_mut()
            .expect("there must be at least one span builder for nonzero advance");

        // SAFETY: Forwarding caller safety contract.
        unsafe { span_builder.advance(count) };
        let is_full = span_builder.remaining_capacity() == 0;

        self.len = self.len.checked_add(count).expect("buffer capacity bounded by virtual memory");
        self.available = self.available.checked_sub(count).expect("guarded by caller contract");

        if is_full {
            self.freeze_full_first_builder();
        }
    }

    /// Begins a vectored write across unfilled slices.
    ///
    /// Optionally caps the write at `max_len` bytes.
    ///
    /// # Panics
    ///
    /// Panics if `max_len > Some(self.remaining_capacity())`. Use
    /// [`begin_vectored_write_checked()`](Self::begin_vectored_write_checked) for a fallible alternative.
    pub fn begin_vectored_write(&mut self, max_len: Option<usize>) -> VectoredWrite<'_, A> {
        self.begin_vectored_write_checked(max_len)
            .expect("max_len exceeds remaining capacity")
    }

    /// Begins a vectored write, or returns `None` if short.
    ///
    /// Returns `None` if `max_len > Some(self.remaining_capacity())`.
    pub fn begin_vectored_write_checked(&mut self, max_len: Option<usize>) -> Option<VectoredWrite<'_, A>> {
        if let Some(max_len) = max_len
            && max_len > self.remaining_capacity()
        {
            return None;
        }
        Some(VectoredWrite { buf: self, max_len })
    }

    fn iter_available_capacity(&mut self, max_len: Option<usize>) -> Remaining<'_, A> {
        let next_span_builder_index = (!self.span_builders_reversed.is_empty()).then_some(0);
        Remaining {
            buf: self,
            next_span_builder_index,
            max_len,
        }
    }

    /// Returns a [`MemoryGuard`] pinning this buffer's blocks.
    pub fn extend_lifetime(&self) -> MemoryGuard {
        MemoryGuard::new(
            self.span_builders_reversed
                .iter()
                .map(SpanBuilder::handle)
                .chain(self.frozen_spans.iter().map(Span::handle))
                .cloned(),
        )
    }
}

#[cfg(any(test, feature = "std"))]
#[cfg_attr(docsrs, doc(cfg(feature = "std")))]
impl<A: Allocator + Clone + Send + 'static> std::io::Write for BytesBuf<A> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.put_slice(buf);
        Ok(buf.len())
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.put_slice(buf);
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(any(test, feature = "seismograph"))]
impl<A: Allocator + Clone + Send + 'static> seismograph_io::Buffer for BytesBuf<A> {
    fn recording_state(&self) -> seismograph_io::BufferState {
        let span_count = self.frozen_spans.len() + usize::from(self.span_builders_reversed.last().is_some_and(|b| !b.is_empty()));
        seismograph_io::BufferState::new(Some(self.identity.get_or_allocate()), self.len(), span_count)
    }
}

#[expect(
    clippy::missing_fields_in_debug,
    reason = "telemetry identity and allocator are intentionally omitted from logical buffer formatting"
)]
impl<A: Allocator + Clone + Send + 'static> core::fmt::Debug for BytesBuf<A> {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let frozen_spans = self.frozen_spans.iter().map(|x| x.len().to_string()).collect::<Vec<_>>().join(", ");
        let span_builders = self
            .span_builders_reversed
            .iter()
            .rev()
            .map(|x| {
                if x.is_empty() {
                    x.remaining_capacity().to_string()
                } else {
                    format!("{} + {}", x.len(), x.remaining_capacity())
                }
            })
            .collect::<Vec<_>>()
            .join(", ");

        f.debug_struct(type_name::<Self>())
            .field("len", &self.len)
            .field("frozen", &self.frozen)
            .field("available", &self.available)
            .field("frozen_spans", &frozen_spans)
            .field("span_builders", &span_builders)
            .finish()
    }
}

#[derive(Debug, Clone, Copy)]
struct ConsumeManifest {
    detach_complete_frozen_spans: usize,
    consume_partial_span_bytes: BlockSize,
}

impl ConsumeManifest {
    const fn required_spans_capacity(&self) -> usize {
        if self.consume_partial_span_bytes != 0 {
            self.detach_complete_frozen_spans.wrapping_add(1)
        } else {
            self.detach_complete_frozen_spans
        }
    }
}

/// Coordinates vectored writes into a [`BytesBuf`].
///
/// Writes into the buffer's unfilled capacity across multiple slices.
#[derive(Debug)]
pub struct VectoredWrite<'a, A: Allocator + Clone + Send + 'static = Global> {
    buf: &'a mut BytesBuf<A>,
    max_len: Option<usize>,
}

impl<A: Allocator + Clone + Send + 'static> VectoredWrite<'_, A> {
    /// Iterates over the unfilled mutable slices of this buffer.
    pub fn slices_mut(&mut self) -> Remaining<'_, A> {
        self.buf.iter_available_capacity(self.max_len)
    }

    /// Extends the lifetime of the memory backing this buffer.
    pub fn extend_lifetime(&self) -> MemoryGuard {
        self.buf.extend_lifetime()
    }

    /// Commits `bytes_written` sequentially initialized bytes.
    ///
    /// Commits bytes written sequentially across the slices exposed by [`slices_mut()`](Self::slices_mut).
    ///
    /// # Safety
    ///
    /// `bytes_written` bytes must have been initialized sequentially from the start of
    /// `slices_mut()`.
    #[expect(clippy::missing_panics_doc, reason = "only unreachable internal invariant panics")]
    pub unsafe fn commit(self, bytes_written: usize) {
        debug_assert!(bytes_written <= self.buf.remaining_capacity());
        if let Some(max_len) = self.max_len {
            debug_assert!(bytes_written <= max_len);
        }

        let mut remaining = bytes_written;
        // #[gamma::skip(relational.gt_to_ge, literal.int_increment, tag = "timeout", reason = "Replacing remaining > 0 with >= 0 loops infinitely on commit.")]
        while remaining > 0 {
            let span_builder = self
                .buf
                .span_builders_reversed
                .last_mut()
                .expect("remaining_capacity guarantees a span builder exists");
            // #[gamma::skip(expr.decrement, tag = "timeout", reason = "Committing remaining - 1 leaves 1 byte uncommitted in an infinite loop.")]
            let to_commit = span_builder.remaining_capacity().min(remaining);
            // SAFETY: Forwarding caller initialization contract.
            unsafe { self.buf.advance(to_commit) };
            remaining = remaining.checked_sub(to_commit).expect("guarded by min()");
        }
    }
}

/// Iterator over unfilled slices of a [`BytesBuf`].
#[derive(Debug)]
pub struct Remaining<'a, A: Allocator + Clone + Send + 'static = Global> {
    buf: &'a mut BytesBuf<A>,
    next_span_builder_index: Option<usize>,
    max_len: Option<usize>,
}

impl<'a, A: Allocator + Clone + Send + 'static> Iterator for Remaining<'a, A> {
    type Item = &'a mut [MaybeUninit<u8>];

    fn next(&mut self) -> Option<Self::Item> {
        let idx = self.next_span_builder_index?;
        // #[gamma::skip(stmt.delete_assign, expr.decrement, literal.int_decrement, tag = "timeout", reason = "Failing to advance next_span_builder_index makes Remaining an infinite iterator.")]
        self.next_span_builder_index = Some(idx.wrapping_add(1));
        if self.next_span_builder_index == Some(self.buf.span_builders_reversed.len()) {
            self.next_span_builder_index = None;
        }

        let storage_idx = self.buf.span_builders_reversed.len().wrapping_sub(idx + 1);
        let span_builder = self
            .buf
            .span_builders_reversed
            .get_mut(storage_idx)
            .expect("iterator cursor within span_builders_reversed bounds");

        let uninit_slice_mut = span_builder.unfilled_slice_mut();
        // SAFETY: Each iteration visits a distinct span builder, so returned mutable slices are
        // pairwise disjoint and valid for the borrow `'a` of `self.buf`.
        let uninit_slice_mut = unsafe { mem::transmute::<&mut [MaybeUninit<u8>], &'a mut [MaybeUninit<u8>]>(uninit_slice_mut) };

        if let Some(max_len) = self.max_len {
            let constrained_len = uninit_slice_mut.len().min(max_len);
            let remaining = max_len.wrapping_sub(constrained_len);
            // #[gamma::skip(cond.always_false, literal.int_increment, tag = "equivalent", reason = "The next call observes max_len == Some(0), computes constrained_len == 0, and returns None identically.")]
            if remaining == 0 {
                // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "The next call observes max_len == Some(0), computes constrained_len == 0, and returns None identically.")]
                self.next_span_builder_index = None;
            }
            self.max_len = Some(remaining);
            if constrained_len == 0 {
                return None;
            }
            Some(uninit_slice_mut.get_mut(..constrained_len).expect("guarded by min()"))
        } else {
            Some(uninit_slice_mut)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_buf_size_is_232_bytes_without_seismograph() {
        assert_eq!(size_of::<BytesBuf<Global>>(), 232 + size_of::<BufferIdentity>());
    }

    #[test]
    fn chunked_region_splits_external_buffer_into_ordered_builders() {
        use std_alloc::alloc::Layout;

        struct RawAlloc {
            ptr: NonNull<u8>,
            layout: Layout,
        }

        // SAFETY: Exclusively owns `ptr` and deallocates it once on drop.
        unsafe impl Send for RawAlloc {}

        impl Drop for RawAlloc {
            fn drop(&mut self) {
                // SAFETY: Matches `Global.allocate(self.layout)` below.
                unsafe { Global.deallocate(self.ptr, self.layout) };
            }
        }

        let layout = Layout::from_size_align(9, 1).unwrap();
        let ptr = Global.allocate(layout).unwrap().cast::<u8>();
        let handle = box_raw_owner(RawAlloc { ptr, layout });
        // SAFETY: `ptr..ptr+9` is exclusively owned by `handle` for the lifetime of the buffer.
        let mut buf = unsafe { BytesBuf::from_handle_region_with_limit::<4>(handle, ptr, 9, Global) };
        assert_eq!(buf.remaining_capacity(), 9);
        assert_eq!(buf.first_unfilled_slice().len(), 4);
        assert_eq!(buf.first_unfilled_slice().as_ptr().cast::<u8>(), ptr.as_ptr());
        // Consuming from an unfrozen front builder proves `frozen` was initialized to 0.
        buf.put_slice(b"01");
        assert_eq!(buf.consume(1), b"0");
        buf.put_slice(b"2345678");
        assert_eq!(buf.remaining_capacity(), 0);
        assert_eq!(buf.consume(4), b"1234");
        let view = buf.into_view();
        assert_eq!(view, b"5678");
        assert_eq!(view.slices().len(), 2);

        // Also exercise the single-span fast path (`len <= MAX_CHUNK`) on the same instantiation.
        let small_layout = Layout::from_size_align(3, 1).unwrap();
        let small_ptr = Global.allocate(small_layout).unwrap().cast::<u8>();
        let small_handle = box_raw_owner(RawAlloc {
            ptr: small_ptr,
            layout: small_layout,
        });
        // SAFETY: `small_ptr..small_ptr+3` is exclusively owned by `small_handle`.
        let mut small_buf = unsafe { BytesBuf::from_handle_region_with_limit::<4>(small_handle, small_ptr, 3, Global) };
        // Consuming before filling proves `frozen` was initialized to 0 on the fast path too.
        small_buf.put_slice(b"xy");
        assert_eq!(small_buf.consume(1), b"x");
        small_buf.put_slice(b"z");
        assert_eq!(small_buf.into_view(), b"yz");
    }

    #[test]
    fn with_capacity_exceeding_max_span_falls_back_to_reserve() {
        assert_eq!(BytesBuf::with_capacity_with_max_span_in::<16>(0, Global).capacity(), 0);

        let mut small = BytesBuf::with_capacity_with_max_span_in::<16>(8, Global);
        assert!(small.remaining_capacity() >= 8);
        small.put_slice(b"12345678");
        assert_eq!(small.into_view(), b"12345678");

        let mut buf = BytesBuf::with_capacity_with_max_span_in::<16>(32, Global);
        assert!(buf.remaining_capacity() >= 32);
        buf.put_byte_repeated(0x7E, 32);
        assert_eq!(buf.into_view(), [0x7E; 32]);
    }
}
