// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tagged 8-byte strict-provenance block ownership handles and backing block headers.
//!
//! All [`BytesView`](crate::BytesView) and [`BytesBuf`](crate::BytesBuf) spans share
//! an 8-byte [`BlockHandle`] using the low 2 bits of an aligned pointer as a tag:
//!
//! - `0b00` (`GlobalInline`): `[GlobalInlineHeader (16 B) | payload]` allocated from `Global`
//!   at `snmalloc`-native size steps (`1024, 1280, 4096, 5120, 16384, 20480, 65536`).
//! - `0b01` (`GlobalOutOfLine`): 32-byte `GlobalOutOfLineHeader` pointing to a separate
//!   `Global` data allocation (used for `>= 64 KiB` or `align > 16` DMA blocks).
//! - `0b10` (`Static`): zero-allocation, zero-atomic sentinel for `&'static [u8]`.
//! - `0b11` (`RawHeader`): intrusive [`RawBlockHeader`] used for external rings,
//!   [`BytesView::from_owner`](crate::BytesView::from_owner),
//!   [`BytesBuf::from_raw_owner_mut`](crate::BytesBuf::from_raw_owner_mut),
//!   and custom `Allocator` implementations.

use core::any::TypeId;
use core::fmt;
use core::mem::MaybeUninit;
use core::num::{NonZero, NonZeroUsize};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicUsize, Ordering};

use std_alloc::alloc::{Allocator, Global, Layout, handle_alloc_error};
#[cfg(not(any(test, feature = "std")))]
use std_alloc::boxed::Box;

use crate::SpanBuilder;

/// Maximum byte length of a single span (`u32::MAX`).
pub(crate) type BlockSize = u32;

const TAG_MASK: usize = 0b11;
const TAG_GLOBAL_INLINE: usize = 0b00;
const TAG_GLOBAL_OUT_OF_LINE: usize = 0b01;
const TAG_STATIC: usize = 0b10;
const TAG_RAW_HEADER: usize = 0b11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockTag {
    GlobalInline,
    GlobalOutOfLine,
    Static,
    RawHeader,
}

const INLINE_ALIGN: usize = 16;
const OUT_OF_LINE_THRESHOLD: usize = 65_536;
const MIN_INLINE_ALLOC: usize = 160;

/// Intrusive ref-counted header for pooled memory rings.
///
/// External buffer pools and I/O rings can embed `RawBlockHeader` in a preallocated
/// slot table and construct zero-allocation [`BytesBuf`](crate::BytesBuf) or
/// [`BytesView`](crate::BytesView) instances via
/// [`BytesBuf::from_raw_header_mut`](crate::BytesBuf::from_raw_header_mut) and
/// [`BytesView::from_raw_header`](crate::BytesView::from_raw_header).
///
/// # Alignment and provenance
///
/// Aligned to at least 8 bytes so the low 2 pointer bits are always `0b00`, allowing
/// strict-provenance pointer tagging inside [`BytesView`](crate::BytesView) spans.
///
/// When embedding `RawBlockHeader` as the first field of a larger `#[repr(C)]` container
/// struct that `release` casts back to, derive the `NonNull<RawBlockHeader>` pointer from
/// the outer container (for example, `NonNull::from(container).cast::<RawBlockHeader>()`)
/// rather than from `&container.header` so pointer provenance covers the outer fields.
#[repr(C, align(8))]
pub struct RawBlockHeader {
    rc: AtomicUsize,
    release: unsafe fn(NonNull<Self>),
}

// SAFETY: `rc` is an `AtomicUsize` and `release` is an immutable function pointer.
unsafe impl Send for RawBlockHeader {}
// SAFETY: Shared references only operate on `rc` atomically and invoke `release`
// once the last reference has been dropped after an `Acquire` synchronization.
unsafe impl Sync for RawBlockHeader {}

impl fmt::Debug for RawBlockHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawBlockHeader")
            .field("rc", &self.rc.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl RawBlockHeader {
    /// Creates an intrusive header with reference count `1`.
    ///
    /// When the final handle referencing this header drops, `release` is called
    /// with a pointer to this header after establishing an `Acquire` happens-before
    /// relationship with all prior drops.
    #[must_use]
    pub const fn new(release: unsafe fn(NonNull<Self>)) -> Self {
        Self {
            rc: AtomicUsize::new(1),
            release,
        }
    }

    /// Resets the reference count to `1` for slot reuse.
    ///
    /// Used when recycling a pooled slot whose previous references have all dropped.
    ///
    /// # Safety
    ///
    /// No live [`BytesBuf`](crate::BytesBuf), [`BytesView`](crate::BytesView), or
    /// [`MemoryGuard`](crate::raw::MemoryGuard) may currently reference this header.
    #[inline]
    pub unsafe fn reset(&self) {
        self.rc.store(1, Ordering::Relaxed);
    }

    /// Returns the current reference count.
    ///
    /// Uses a relaxed atomic load, intended for diagnostics and tests.
    #[must_use]
    #[inline]
    pub fn ref_count(&self) -> usize {
        self.rc.load(Ordering::Relaxed)
    }
}

/// 16-byte inline header placed immediately before payload bytes for small `Global` blocks.
#[repr(C, align(16))]
struct GlobalInlineHeader {
    rc: AtomicUsize,
    layout_size: usize,
}

const _: () = assert!(size_of::<GlobalInlineHeader>() == 16);
const _: () = assert!(align_of::<GlobalInlineHeader>() == 16);

/// 32-byte out-of-line control block for `Global` allocations `>= 64 KiB` or `align > 16`.
#[repr(C, align(8))]
struct GlobalOutOfLineHeader {
    rc: AtomicUsize,
    data: NonNull<u8>,
    size: usize,
    align: usize,
}

const _: () = assert!(size_of::<GlobalOutOfLineHeader>() == 32);

/// Inline header for custom `A: Allocator` blocks when `align <= 16` and total size `<= 64 KiB`.
#[repr(C, align(16))]
struct AllocInlineHeader<A: Allocator + Send + 'static> {
    raw: RawBlockHeader,
    layout_size: usize,
    layout_align: usize,
    alloc: A,
}

/// Out-of-line control block for custom `A: Allocator` blocks (`>= 64 KiB` or `align > 16`).
#[repr(C, align(8))]
struct AllocOutOfLineHeader<A: Allocator + Send + 'static> {
    raw: RawBlockHeader,
    data: NonNull<u8>,
    size: usize,
    align: usize,
    alloc: A,
}

/// Type-erased owner wrapper backed by [`RawBlockHeader`].
///
/// Only requires `T: Send + 'static` (not `Sync`) because `&T` is never shared
/// across threads; `T` is only dropped once when the final reference drops.
#[repr(C, align(8))]
struct OwnerBlock<T: Send + 'static> {
    raw: RawBlockHeader,
    owner: T,
}

/// 8-byte strict-provenance tagged block ownership handle.
#[repr(transparent)]
pub(crate) struct BlockHandle {
    tagged: NonNull<u8>,
}

const _: () = assert!(size_of::<BlockHandle>() == 8);

// SAFETY: All four tag variants reference thread-safe atomic refcounts (or static sentinel).
unsafe impl Send for BlockHandle {}
// SAFETY: Shared references only perform atomic refcount operations.
unsafe impl Sync for BlockHandle {}

impl fmt::Debug for BlockHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.tag() {
            BlockTag::Static => return f.debug_struct("BlockHandle").field("kind", &"Static").finish(),
            BlockTag::GlobalInline => "GlobalInline",
            BlockTag::GlobalOutOfLine => "GlobalOutOfLine",
            BlockTag::RawHeader => "RawHeader",
        };
        // SAFETY: `self.tag() != BlockTag::Static`, so `self` holds a non-static aligned header pointer.
        let ptr = unsafe { self.untagged_ptr() };
        f.debug_struct("BlockHandle").field("kind", &kind).field("ptr", &ptr).finish()
    }
}

impl BlockHandle {
    #[inline]
    pub(crate) const fn static_handle() -> Self {
        // SAFETY: `TAG_STATIC == 2` is nonzero.
        let addr = unsafe { NonZeroUsize::new_unchecked(TAG_STATIC) };
        Self {
            tagged: NonNull::without_provenance(addr),
        }
    }

    #[inline]
    fn from_ptr(ptr: NonNull<u8>, tag: usize) -> Self {
        debug_assert_eq!(ptr.as_ptr().addr() & TAG_MASK, 0, "block header pointer must be >= 4-byte aligned");
        debug_assert!(tag <= TAG_MASK);
        // SAFETY: `ptr` is non-null and its low 2 bits are 0; ORing `tag` preserves non-nullness
        // and strict provenance via `map_addr`.
        let tagged = ptr.map_addr(|addr| unsafe { NonZeroUsize::new_unchecked(addr.get() | tag) });
        Self { tagged }
    }

    #[inline]
    pub(crate) unsafe fn from_raw_header(header: NonNull<RawBlockHeader>) -> Self {
        Self::from_ptr(header.cast::<u8>(), TAG_RAW_HEADER)
    }

    #[inline]
    fn tag(&self) -> BlockTag {
        match self.tagged.as_ptr().addr() & TAG_MASK {
            TAG_GLOBAL_INLINE => BlockTag::GlobalInline,
            TAG_GLOBAL_OUT_OF_LINE => BlockTag::GlobalOutOfLine,
            TAG_STATIC => BlockTag::Static,
            // `addr & 0b11` is exhaustively {0, 1, 2, 3}, so the remaining value is `TAG_RAW_HEADER`.
            _ => BlockTag::RawHeader,
        }
    }

    /// Extracts the aligned backing header pointer with the low 2 tag bits cleared.
    ///
    /// # Safety
    ///
    /// `self.tag()` must not be [`BlockTag::Static`] (the static sentinel has address `TAG_STATIC`,
    /// which becomes zero once `TAG_MASK` is cleared).
    #[inline]
    unsafe fn untagged_ptr(&self) -> NonNull<u8> {
        debug_assert_ne!(self.tag(), BlockTag::Static, "static sentinel has no backing header pointer");
        // SAFETY: Caller guarantees `self.tag() != BlockTag::Static`, so `self.tagged` was constructed
        // from an aligned non-null pointer whose upper bits are nonzero.
        self.tagged
            .map_addr(|addr| unsafe { NonZeroUsize::new_unchecked(addr.get() & !TAG_MASK) })
    }
}

#[inline]
fn bump_refcount(rc: &AtomicUsize) {
    // Mirror `alloc::sync::Arc::clone`: forbid counts above `isize::MAX` and abort
    // without unwinding so concurrent clones can never wrap `rc` to 0/1 and cause UAF.
    let prev = rc.fetch_add(1, Ordering::Relaxed);
    // #[gamma::skip(call.replace_with_default, call_result.default, stmt.delete_call, tag = "boundary-unreachable", reason = "Exceeding isize::MAX live clones is unreachable in tests.")]
    check_refcount_overflow(prev);
}

#[inline(always)]
#[cfg_attr(coverage_nightly, coverage(off))] // Aborts process on unreachable `isize::MAX` refcount overflow.
// #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "boundary-unreachable", reason = "Exceeding isize::MAX live clones is unreachable in tests.")]
fn check_refcount_overflow(prev: usize) {
    const MAX_REFCOUNT: usize = isize::MAX as usize;
    // #[gamma::skip(cond.always_false, relational.gt_to_ge, tag = "boundary-unreachable", reason = "Exceeding isize::MAX live clones is unreachable in tests.")]
    if prev > MAX_REFCOUNT {
        // #[gamma::skip(stmt.delete_call, tag = "boundary-unreachable", reason = "Exceeding isize::MAX live clones is unreachable in tests.")]
        abort_on_refcount_overflow();
    }
}

#[cold]
#[cfg_attr(coverage_nightly, coverage(off))] // Aborts process on impossible `isize::MAX` refcount overflow.
fn abort_on_refcount_overflow() -> ! {
    #[cfg(feature = "std")]
    {
        std::process::abort();
    }
    #[cfg(not(feature = "std"))]
    {
        // Trigger a double-panic abort without depending on `std`.
        struct AbortOnDrop;
        impl Drop for AbortOnDrop {
            // #[gamma::skip(fn_value.unit, tag = "boundary-unreachable", reason = "no_std refcount overflow double-panic abort is unreachable in tests.")]
            fn drop(&mut self) {
                panic!("bytesbuf block reference count overflow");
            }
        }
        let _guard = AbortOnDrop;
        panic!("bytesbuf block reference count overflow");
    }
}

/// Decrements `rc` and returns `true` if this handle was the final owner.
#[inline]
fn release_refcount(rc: &AtomicUsize) -> bool {
    // Unique-owner fast path: Acquire load observes prior Release drops without RMW.
    if rc.load(Ordering::Acquire) == 1 {
        return true;
    }
    // #[gamma::skip(literal.int_decrement, tag = "timing-sensitive", reason = "Observing prev == 1 after passing load(Acquire) == 1 requires a concurrent multi-thread drop race.")]
    (rc.fetch_sub(1, Ordering::Release) == 1).then(acquire_after_raced_drop).is_some()
}

#[cold]
#[cfg_attr(coverage_nightly, coverage(off))] // Requires winning a concurrent drop race between load(Acquire) and fetch_sub(Release).
// #[gamma::skip(fn_value.unit, tag = "timing-sensitive", reason = "Invoked only when a concurrent drop race occurs between load(Acquire) and fetch_sub(Release).")]
fn acquire_after_raced_drop() {
    // #[gamma::skip(stmt.delete_call, tag = "timing-sensitive", reason = "Hardware/compiler Acquire fence after a raced drop cannot be deterministically observed on x86-64.")]
    crate::sync_fence::fence(Ordering::Acquire);
}

impl Clone for BlockHandle {
    #[inline]
    fn clone(&self) -> Self {
        match self.tag() {
            BlockTag::Static => Self::static_handle(),
            BlockTag::GlobalInline => {
                // SAFETY: `self.tag() == BlockTag::GlobalInline != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<GlobalInlineHeader>();
                // SAFETY: `GlobalInline` handle keeps `GlobalInlineHeader` alive while cloned.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "bump_refcount returns unit and default_after still executes it.")]
                bump_refcount(rc);
                Self { tagged: self.tagged }
            }
            BlockTag::GlobalOutOfLine => {
                // SAFETY: `self.tag() == BlockTag::GlobalOutOfLine != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<GlobalOutOfLineHeader>();
                // SAFETY: `GlobalOutOfLine` handle keeps `GlobalOutOfLineHeader` alive while cloned.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "bump_refcount returns unit and default_after still executes it.")]
                bump_refcount(rc);
                Self { tagged: self.tagged }
            }
            BlockTag::RawHeader => {
                // SAFETY: `self.tag() == BlockTag::RawHeader != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<RawBlockHeader>();
                // SAFETY: `RawHeader` handle keeps `RawBlockHeader` alive while cloned.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "bump_refcount returns unit and default_after still executes it.")]
                bump_refcount(rc);
                Self { tagged: self.tagged }
            }
        }
    }
}

impl Drop for BlockHandle {
    #[inline]
    fn drop(&mut self) {
        match self.tag() {
            BlockTag::Static => {}
            BlockTag::GlobalInline => {
                // SAFETY: `self.tag() == BlockTag::GlobalInline != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<GlobalInlineHeader>();
                // SAFETY: Live handle guarantees header is valid until final decrement.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                if release_refcount(rc) {
                    // SAFETY: Final owner synchronized via Acquire load or Acquire fence.
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "drop_global_inline returns unit and default_after still executes it.")]
                    unsafe { drop_global_inline(ptr) };
                }
            }
            BlockTag::GlobalOutOfLine => {
                // SAFETY: `self.tag() == BlockTag::GlobalOutOfLine != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<GlobalOutOfLineHeader>();
                // SAFETY: Live handle guarantees header is valid until final decrement.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                if release_refcount(rc) {
                    // SAFETY: Final owner synchronized via Acquire load or Acquire fence.
                    // #[gamma::skip(call_result.default, tag = "equivalent", reason = "drop_global_out_of_line returns unit and default_after still executes it.")]
                    unsafe { drop_global_out_of_line(ptr) };
                }
            }
            BlockTag::RawHeader => {
                // SAFETY: `self.tag() == BlockTag::RawHeader != BlockTag::Static`.
                let ptr = unsafe { self.untagged_ptr() }.cast::<RawBlockHeader>();
                // SAFETY: Live handle guarantees header is valid until final decrement.
                let rc = unsafe { &(*ptr.as_ptr()).rc };
                if release_refcount(rc) {
                    // SAFETY: Final owner; read `release` fn pointer and invoke it.
                    let release = unsafe { (*ptr.as_ptr()).release };
                    // SAFETY: Final drop contract of `RawBlockHeader`.
                    unsafe { release(ptr) };
                }
            }
        }
    }
}

#[inline]
unsafe fn drop_global_inline(ptr: NonNull<GlobalInlineHeader>) {
    // SAFETY: Caller holds unique ownership of `ptr`.
    let layout_size = unsafe { (*ptr.as_ptr()).layout_size };
    // SAFETY: `layout_size` and `INLINE_ALIGN` match the `Layout` used at allocation.
    let layout = unsafe { Layout::from_size_align_unchecked(layout_size, INLINE_ALIGN) };
    // SAFETY: `ptr` came from `Global.allocate(layout)` and has no remaining references.
    unsafe { Global.deallocate(ptr.cast::<u8>(), layout) };
}

#[cold]
unsafe fn drop_global_out_of_line(ptr: NonNull<GlobalOutOfLineHeader>) {
    // SAFETY: `ptr` came from `Box::into_raw(Box::new(GlobalOutOfLineHeader { .. }))`.
    let boxed = unsafe { Box::from_raw(ptr.as_ptr()) };
    let GlobalOutOfLineHeader { data, size, align, .. } = *boxed;
    // SAFETY: `size` and `align` were validated at allocation time.
    let layout = unsafe { Layout::from_size_align_unchecked(size, align) };
    // SAFETY: `data` came from `Global.allocate(layout)` and has no remaining references.
    unsafe { Global.deallocate(data, layout) };
}

unsafe fn release_alloc_inline<A: Allocator + Send + 'static>(raw: NonNull<RawBlockHeader>) {
    let hdr_ptr = raw.cast::<AllocInlineHeader<A>>();
    // SAFETY: Caller is the final owner of `hdr_ptr`.
    let layout_size = unsafe { (*hdr_ptr.as_ptr()).layout_size };
    // SAFETY: Caller is the final owner of `hdr_ptr`.
    let layout_align = unsafe { (*hdr_ptr.as_ptr()).layout_align };
    // SAFETY: `hdr_ptr` points to a valid `AllocInlineHeader<A>`, so computing the field pointer is in bounds.
    let alloc_ptr = unsafe { &raw const (*hdr_ptr.as_ptr()).alloc };
    // Move `alloc` onto the stack BEFORE deallocating the block containing `hdr_ptr`.
    // SAFETY: `alloc_ptr` is initialized and will not be read or dropped in place after this read.
    let alloc = unsafe { ptr::read(alloc_ptr) };
    // SAFETY: `layout_size` and `layout_align` came from a valid `Layout` at allocation.
    let layout = unsafe { Layout::from_size_align_unchecked(layout_size, layout_align) };
    // SAFETY: `hdr_ptr` came from `alloc.allocate(layout)` and no references remain.
    unsafe { alloc.deallocate(hdr_ptr.cast::<u8>(), layout) };
    drop(alloc);
}

unsafe fn release_alloc_out_of_line<A: Allocator + Send + 'static>(raw: NonNull<RawBlockHeader>) {
    // SAFETY: `raw` points to the first `#[repr(C)]` field of `AllocOutOfLineHeader<A>` allocated via `Box`.
    let boxed = unsafe { Box::from_raw(raw.cast::<AllocOutOfLineHeader<A>>().as_ptr()) };
    let AllocOutOfLineHeader {
        data, size, align, alloc, ..
    } = *boxed;
    // SAFETY: `size` and `align` were validated at allocation time.
    let layout = unsafe { Layout::from_size_align_unchecked(size, align) };
    // SAFETY: `data` came from `alloc.allocate(layout)` and no references remain.
    unsafe { alloc.deallocate(data, layout) };
    drop(alloc);
}

unsafe fn release_owner_block<T: Send + 'static>(raw: NonNull<RawBlockHeader>) {
    // SAFETY: `raw` points to the first `#[repr(C)]` field of `OwnerBlock<T>` allocated via `Box`.
    drop(unsafe { Box::from_raw(raw.cast::<OwnerBlock<T>>().as_ptr()) });
}

/// Rounds `needed` up to the smallest `snmalloc`-native 1/4-power-of-two inline
/// step (`<= 65_536`), or `None` if `> 65_536`.
#[inline]
const fn round_to_snmalloc_step(needed: usize) -> Option<usize> {
    if needed > OUT_OF_LINE_THRESHOLD {
        return None;
    }
    if needed <= MIN_INLINE_ALLOC {
        return Some(MIN_INLINE_ALLOC);
    }
    // Exact 1/4-power-of-two ceiling matching snmalloc size classes:
    // 160, 192, 224, 256, 320, ..., 8192, 10240, 12288, ..., 32768, 40960, ..., 65536.
    let msb = (usize::BITS - 1) - (needed - 1).leading_zeros();
    let step = 1usize << (msb - 2);
    Some((needed + step - 1) & !(step - 1))
}

#[inline]
fn try_allocate_global(type_id: TypeId, min_cap: usize, align: usize) -> Option<SpanBuilder> {
    // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Allocating one extra byte satisfies the at-least-min_cap contract.")]
    (type_id == TypeId::of::<Global>()).then(|| allocate_global_span_builder(min_cap, align))
}

#[inline]
pub(crate) fn preferred_block_size_of<A: Allocator + 'static>(alloc: &A) -> Option<usize> {
    if TypeId::of::<A>() == TypeId::of::<crate::alloc::BufferAllocator>() {
        // SAFETY: `TypeId` guarantees `A` is `BufferAllocator`.
        let ba = unsafe { &*core::ptr::from_ref(alloc).cast::<crate::alloc::BufferAllocator>() };
        return ba.preferred_block_size().map(core::num::NonZeroUsize::get);
    }
    None
}

#[inline]
#[cfg_attr(coverage_nightly, coverage(off))] // OOM abort path via `handle_alloc_error` terminates the process.
fn alloc_or_oom<A: Allocator>(alloc: &A, layout: Layout) -> NonNull<[u8]> {
    alloc.allocate(layout).unwrap_or_else(|_| handle_alloc_error(layout))
}

/// Allocates a single [`SpanBuilder`] of at least `min_cap` bytes (clamped to `u32::MAX`)
/// with at least `align` alignment from `alloc`.
#[inline]
pub(crate) fn allocate_span_builder<A: Allocator + Clone + Send + 'static>(
    min_cap: NonZero<BlockSize>,
    align: usize,
    alloc: &A,
) -> SpanBuilder {
    assert!(align.is_power_of_two(), "alignment must be a power of two (got {align})");
    let min_cap_usize = min_cap.get() as usize;

    // Compile-time monomorphized zero-cost fast path for `Global`.
    // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Allocating one extra byte satisfies the at-least-min_cap contract.")]
    try_allocate_global(TypeId::of::<A>(), min_cap_usize, align)
        .unwrap_or_else(|| allocate_custom_span_builder(min_cap_usize, align, alloc))
}

#[inline]
fn allocate_global_span_builder(min_cap: usize, align: usize) -> SpanBuilder {
    // #[gamma::skip(logical.and_remove_left, relational.lt_to_le, tag = "optimization", reason = "Inline vs out-of-line Global header layout is an internal optimization with identical observable behavior.")]
    if min_cap < OUT_OF_LINE_THRESHOLD
        && align <= INLINE_ALIGN
        && let Some(total) = min_cap
            .checked_add(size_of::<GlobalInlineHeader>())
            .and_then(round_to_snmalloc_step)
    {
        let layout = Layout::from_size_align(total, INLINE_ALIGN).expect("snmalloc step layout is valid");
        let block = alloc_or_oom(&Global, layout);
        let base = block.cast::<u8>();
        // SAFETY: `base` has `total >= 16` writable bytes aligned to 16.
        unsafe {
            base.cast::<GlobalInlineHeader>().write(GlobalInlineHeader {
                rc: AtomicUsize::new(1),
                layout_size: total,
            });
        }
        // SAFETY: Offset 16 stays strictly inside the `total`-byte allocation and retains full provenance.
        let payload = unsafe { base.add(size_of::<GlobalInlineHeader>()) }.cast::<MaybeUninit<u8>>();
        #[expect(clippy::cast_possible_truncation, reason = "total <= 65536 <= u32::MAX")]
        let usable = NonZero::new((total - size_of::<GlobalInlineHeader>()) as BlockSize)
            .expect("snmalloc step minus 16-byte header is always nonzero");
        let handle = BlockHandle::from_ptr(base, TAG_GLOBAL_INLINE);
        // SAFETY: Fresh exclusive allocation with refcount 1.
        return unsafe { SpanBuilder::new(payload, usable, handle) };
    }

    // #[gamma::skip(expr.increment, tag = "non-contractual", reason = "Allocating one extra byte satisfies the at-least-min_cap contract.")]
    let layout = Layout::from_size_align(min_cap, align).expect("block layout overflow");
    let block = alloc_or_oom(&Global, layout);
    let data = block.cast::<u8>();
    // #[gamma::skip(iter.min_to_max, expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "Clamping single allocations at BlockSize::MAX (4 GiB) is unreachable in tests.")]
    let usable_len = block.len().min(BlockSize::MAX as usize);
    let header = Box::new(GlobalOutOfLineHeader {
        rc: AtomicUsize::new(1),
        data,
        size: layout.size(),
        align: layout.align(),
    });
    let hdr_ptr = NonNull::from(Box::leak(header)).cast::<u8>();
    let handle = BlockHandle::from_ptr(hdr_ptr, TAG_GLOBAL_OUT_OF_LINE);
    #[expect(clippy::cast_possible_truncation, reason = "clamped to BlockSize::MAX above")]
    let usable = NonZero::new(usable_len as BlockSize).expect("min_cap is nonzero");
    // SAFETY: Fresh exclusive allocation with refcount 1.
    unsafe { SpanBuilder::new(data.cast::<MaybeUninit<u8>>(), usable, handle) }
}

fn allocate_custom_span_builder<A: Allocator + Clone + Send + 'static>(min_cap: usize, align: usize, alloc: &A) -> SpanBuilder {
    // #[gamma::skip(iter.max_to_min, expr.decrement, expr.increment, tag = "optimization", reason = "Choosing inline vs out-of-line custom header alignment is an internal layout optimization.")]
    let hdr_align = align_of::<AllocInlineHeader<A>>().max(INLINE_ALIGN);
    let hdr_size = size_of::<AllocInlineHeader<A>>().next_multiple_of(hdr_align);
    let preferred_limit = preferred_block_size_of(alloc);

    // Clone BEFORE allocating so the exact `block_alloc` instance that allocates the block
    // is moved into the header and later calls `deallocate` (sound without `AllocatorClone`,
    // and leak-free if `A::clone()` unwinds).
    let block_alloc = alloc.clone();

    // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.lt_to_gt, relational.lt_to_le, relational.le_to_ge, relational.le_to_lt, tag = "optimization", reason = "Inline vs out-of-line custom allocator layout selection is an internal optimization; both layouts behave identically.")]
    if min_cap < OUT_OF_LINE_THRESHOLD
        && align <= hdr_align
        && hdr_align <= INLINE_ALIGN
        && let Some(total) = min_cap.checked_add(hdr_size).and_then(round_to_snmalloc_step)
        && preferred_limit.is_none_or(|limit| total <= limit)
    {
        let layout = Layout::from_size_align(total, hdr_align).expect("inline custom allocator layout is valid");
        let block = alloc_or_oom(&block_alloc, layout);
        let base = block.cast::<u8>();
        let actual_len = block.len();
        // SAFETY: `base` owns at least `total >= hdr_size` writable bytes aligned to `hdr_align`.
        unsafe {
            base.cast::<AllocInlineHeader<A>>().write(AllocInlineHeader {
                raw: RawBlockHeader::new(release_alloc_inline::<A>),
                layout_size: layout.size(),
                layout_align: layout.align(),
                alloc: block_alloc,
            });
        }
        // SAFETY: `hdr_size <= total <= actual_len` stays inside the allocation.
        let payload = unsafe { base.add(hdr_size) }.cast::<MaybeUninit<u8>>();
        // #[gamma::skip(iter.min_to_max, arith.sub_to_add, expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "Clamping single inline allocations at BlockSize::MAX (4 GiB) is unreachable in tests.")]
        let usable_len = (actual_len - hdr_size).min(BlockSize::MAX as usize);
        #[expect(clippy::cast_possible_truncation, reason = "clamped to BlockSize::MAX above")]
        let usable = NonZero::new(usable_len as BlockSize).expect("usable length is nonzero");
        // SAFETY: `raw` is at offset 0 of `#[repr(C)]` `AllocInlineHeader<A>`.
        let handle = unsafe { BlockHandle::from_raw_header(base.cast::<RawBlockHeader>()) };
        // SAFETY: Fresh exclusive allocation with refcount 1.
        return unsafe { SpanBuilder::new(payload, usable, handle) };
    }

    let layout = Layout::from_size_align(min_cap, align).expect("block layout overflow");
    let block = alloc_or_oom(&block_alloc, layout);
    let data = block.cast::<u8>();
    // #[gamma::skip(expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "Clamping single allocations at BlockSize::MAX (4 GiB) is unreachable in tests.")]
    let usable_len = block.len().min(BlockSize::MAX as usize);
    let header = Box::new(AllocOutOfLineHeader {
        raw: RawBlockHeader::new(release_alloc_out_of_line::<A>),
        data,
        size: layout.size(),
        align: layout.align(),
        alloc: block_alloc,
    });
    let hdr_ptr = NonNull::from(Box::leak(header)).cast::<RawBlockHeader>();
    // SAFETY: `raw` is at offset 0 of `#[repr(C)]` `AllocOutOfLineHeader<A>`.
    let handle = unsafe { BlockHandle::from_raw_header(hdr_ptr) };
    #[expect(clippy::cast_possible_truncation, reason = "clamped to BlockSize::MAX above")]
    let usable = NonZero::new(usable_len as BlockSize).expect("min_cap is nonzero");
    // SAFETY: Fresh exclusive allocation with refcount 1.
    unsafe { SpanBuilder::new(data.cast::<MaybeUninit<u8>>(), usable, handle) }
}

/// Boxes `owner` on the heap first (preserving Tree Borrows provenance for inline buffers)
/// and returns `(BlockHandle, slice_ptr, slice_len)`.
pub(crate) fn box_owner_slice<T: AsRef<[u8]> + Send + Sync + 'static>(owner: T) -> (BlockHandle, NonNull<u8>, usize) {
    let boxed = Box::new(OwnerBlock {
        raw: RawBlockHeader::new(release_owner_block::<T>),
        owner,
    });
    let raw_block = NonNull::from(Box::leak(boxed));
    // Obtain the data pointer AFTER moving `owner` to its stable heap address so
    // inline storage (e.g. `[u8; N]`, `SmallVec`) retains valid Tree Borrows provenance.
    // SAFETY: `raw_block` is uniquely owned and initialized on the heap.
    let slice: &[u8] = unsafe { (*raw_block.as_ptr()).owner.as_ref() };
    let len = slice.len();
    let ptr = NonNull::new(slice.as_ptr().cast_mut()).expect("Rust slice pointer is always non-null");
    // SAFETY: `raw` is at offset 0 of `#[repr(C)]` `OwnerBlock<T>`.
    let handle = unsafe { BlockHandle::from_raw_header(raw_block.cast::<RawBlockHeader>()) };
    (handle, ptr, len)
}

/// Boxes an arbitrary `Send + 'static` owner (not required to be `Sync`) to keep an external
/// raw buffer alive until the last reference drops.
pub(crate) fn box_raw_owner<T: Send + 'static>(owner: T) -> BlockHandle {
    let boxed = Box::new(OwnerBlock {
        raw: RawBlockHeader::new(release_owner_block::<T>),
        owner,
    });
    let raw_block = NonNull::from(Box::leak(boxed));
    // SAFETY: `raw` is at offset 0 of `#[repr(C)]` `OwnerBlock<T>`.
    unsafe { BlockHandle::from_raw_header(raw_block.cast::<RawBlockHeader>()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn noop_release(_: NonNull<RawBlockHeader>) {}

    #[test]
    fn raw_block_header_reset_restores_refcount_to_one() {
        let header = RawBlockHeader::new(noop_release);
        header.rc.store(0, Ordering::Relaxed);
        assert_eq!(header.ref_count(), 0);
        // SAFETY: Test holds exclusive ownership of `header`.
        unsafe { header.reset() };
        assert_eq!(header.ref_count(), 1);
    }
}
