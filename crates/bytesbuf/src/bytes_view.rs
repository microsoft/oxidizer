// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::hash::{Hash, Hasher};
use core::iter::{self, FusedIterator};
use core::num::NonZero;
use core::ops::{Bound, RangeBounds};
use core::ptr::NonNull;

#[cfg(any(test, feature = "std"))]
use nm::{Event, Magnitude};
use smallvec::SmallVec;
#[cfg(not(any(test, feature = "std")))]
use std_alloc::vec::Vec;

use crate::block::{BlockHandle, BlockSize, RawBlockHeader, box_owner_slice};
use crate::memory_guard::MemoryGuard;
use crate::telemetry::BufferIdentity;
use crate::{MAX_INLINE_SPANS, Span};

/// Immutable, zero-copy view over a sequence of bytes.
///
/// Non-generic and `'static`. `BytesView` never allocates memory to copy bytes — use
/// [`BytesBuf::from_slice`](crate::BytesBuf::from_slice) / [`BytesBuf::from_slice_in`](crate::BytesBuf::from_slice_in)
/// + [`.into_view()`](crate::BytesBuf::into_view) when copying from a borrowed `&[u8]`.
///
/// # Choosing a constructor
///
/// | Need | Constructor |
/// |------|-------------|
/// | Empty view | [`BytesView::new`] / [`Default`] |
/// | Borrowed `'static` bytes (zero alloc, zero atomics) | [`BytesView::from_static`] / `From<&'static [u8]>` |
/// | Owned `Vec<u8>`, `Box<[u8]>`, `String`, `bytes::Bytes` | `BytesView::from(...)` |
/// | Any other owned `AsRef<[u8]> + Send + Sync + 'static` | [`BytesView::from_owner`] |
/// | Concatenate existing views zero-copy | [`BytesView::from_views`] |
/// | Copy bytes from a borrowed `&[u8]` | [`BytesBuf::from_slice`](crate::BytesBuf::from_slice) → [`.into_view()`](crate::BytesBuf::into_view) |
/// | Wrap an intrusive [`RawBlockHeader`] slot (`unsafe`) | [`BytesView::from_raw_header`] |
///
/// # Example
///
/// ```
/// use bytesbuf::BytesView;
///
/// let mut view = BytesView::from_static(b"Hello!");
/// assert_eq!(view.get_byte(), b'H');
/// assert_eq!(view, b"ello!");
/// ```
#[derive(Debug)]
pub struct BytesView {
    identity: BufferIdentity,

    /// Spans stored in reverse order so `.last()` is the logical front span.
    pub(crate) spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]>,

    /// Cached total byte length across all spans.
    len: usize,
}

impl Clone for BytesView {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            identity: BufferIdentity::new(),
            spans_reversed: self.spans_reversed.clone(),
            len: self.len,
        }
    }
}

impl BytesView {
    /// Creates an empty view with zero allocations and zero atomics.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            identity: BufferIdentity::new(),
            spans_reversed: SmallVec::new_const(),
            len: 0,
        }
    }

    /// Creates a zero-copy view over a `'static` byte slice.
    ///
    /// Performs **zero heap allocations and zero atomic operations** (including on
    /// clone and drop).
    #[must_use]
    pub fn from_static(bytes: &'static [u8]) -> Self {
        if bytes.is_empty() {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "BytesView::default delegates to BytesView::new.")]
            return Self::new();
        }
        let ptr = NonNull::from(bytes).cast::<u8>();
        // SAFETY: `bytes` has `'static` lifetime and is immutable.
        unsafe { Self::from_handle_slices(BlockHandle::static_handle(), ptr, bytes.len()) }
    }

    /// Creates a zero-copy view over any owned immutable byte container.
    ///
    /// Boxes `owner` on the heap before obtaining its slice pointer so inline
    /// buffers (such as `[u8; N]` or `SmallVec`) remain sound under strict
    /// provenance and Tree Borrows.
    #[must_use]
    pub fn from_owner<T: AsRef<[u8]> + Send + Sync + 'static>(owner: T) -> Self {
        let (handle, ptr, len) = box_owner_slice(owner);
        if len == 0 {
            drop(handle);
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "BytesView::default delegates to BytesView::new.")]
            return Self::new();
        }
        // SAFETY: `ptr..ptr+len` is owned and immutable for the lifetime of `handle`.
        unsafe { Self::from_handle_slices(handle, ptr, len) }
    }

    /// Creates a zero-copy view backed by a [`RawBlockHeader`].
    ///
    /// Covers `[ptr, ptr + len)` governed by an intrusive [`RawBlockHeader`] whose
    /// reference count is initialized to `1`.
    ///
    /// # Safety
    ///
    /// - `header` must point to a valid [`RawBlockHeader`] with refcount `1`.
    /// - `[ptr, ptr + len)` must contain initialized, immutable bytes until `release` runs.
    #[must_use]
    pub unsafe fn from_raw_header(header: NonNull<RawBlockHeader>, ptr: NonNull<u8>, len: usize) -> Self {
        // SAFETY: Caller guarantees `header` is a valid aligned `RawBlockHeader` with refcount 1.
        let handle = unsafe { BlockHandle::from_raw_header(header) };
        if len == 0 {
            drop(handle);
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "BytesView::default delegates to BytesView::new.")]
            return Self::new();
        }
        // SAFETY: Caller guarantees `[ptr, ptr + len)` is initialized and immutable until `handle` drops.
        unsafe { Self::from_handle_slices(handle, ptr, len) }
    }

    #[inline]
    unsafe fn from_handle_slices(handle: BlockHandle, ptr: NonNull<u8>, len: usize) -> Self {
        // SAFETY: Forwarding caller contract for `[ptr, ptr + len)`.
        unsafe { Self::from_handle_slices_with_limit::<{ BlockSize::MAX }>(handle, ptr, len) }
    }

    #[inline]
    unsafe fn from_handle_slices_with_limit<const MAX_CHUNK: BlockSize>(handle: BlockHandle, ptr: NonNull<u8>, len: usize) -> Self {
        // Fast path: 99.9999% of views fit in a single u32::MAX span — move `handle` directly (0 atomics!).
        // #[gamma::skip(relational.le_to_lt, tag = "optimization", reason = "When len == MAX_CHUNK the fallback chunk loop produces an identical single span.")]
        if len <= MAX_CHUNK as usize
            && let Ok(len_u32) = BlockSize::try_from(len)
        {
            let mut spans_reversed = SmallVec::new_const();
            // SAFETY: Caller guarantees `[ptr, ptr + len)` is initialized and immutable.
            spans_reversed.push(unsafe { Span::new(ptr, len_u32, handle) });
            return Self::from_spans_reversed_with_len(spans_reversed, len);
        }

        let mut spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::new_const();
        let mut offset = 0usize;
        let mut remaining = len;
        // #[gamma::skip(relational.gt_to_ge, tag = "oom", reason = "Replacing remaining > 0 with >= 0 loops infinitely and exhausts memory.")]
        while remaining > 0 {
            let chunk = remaining.min(MAX_CHUNK as usize);
            #[expect(clippy::cast_possible_truncation, reason = "clamped to MAX_CHUNK <= BlockSize::MAX above")]
            let chunk_u32 = chunk as BlockSize;
            // SAFETY: `offset + chunk <= len` stays within `[ptr, ptr + len)`.
            let chunk_ptr = unsafe { ptr.add(offset) };
            // SAFETY: Caller guarantees initialized immutable memory.
            spans_reversed.push(unsafe { Span::new(chunk_ptr, chunk_u32, handle.clone()) });
            offset += chunk;
            // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, tag = "oom", reason = "Not decrementing remaining causes an unbounded allocation loop and OOM.")]
            remaining -= chunk;
        }
        drop(handle);
        spans_reversed.reverse();
        Self::from_spans_reversed_with_len(spans_reversed, len)
    }

    pub(crate) fn take_identity(&self) -> crate::telemetry::TransferredIdentity {
        self.identity.take()
    }

    pub(crate) fn replace_identity(&self, id: crate::telemetry::TransferredIdentity) {
        self.identity.replace(id);
    }

    #[inline]
    pub(crate) fn from_spans_reversed_with_len(spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]>, len: usize) -> Self {
        #[cfg(debug_assertions)]
        {
            let mut sum = 0usize;
            for span in &spans_reversed {
                assert!(!span.is_empty());
                sum = sum.checked_add(span.len() as usize).expect("span sum overflow");
            }
            assert_eq!(sum, len);
        }

        // #[gamma::skip(stmt.delete_call, tag = "non-contractual", reason = "Internal nm telemetry histogram observation has no behavioral contract.")]
        #[cfg(any(test, feature = "std"))]
        VIEW_CREATED_SPANS.with(|x| x.observe(spans_reversed.len()));

        Self {
            identity: BufferIdentity::new(),
            spans_reversed,
            len,
        }
    }

    pub(crate) fn from_spans_reversed(spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]>) -> Self {
        // #[gamma::skip(stmt.delete_call, tag = "non-contractual", reason = "Debug-only invariant assertion never fails on valid spans.")]
        #[cfg(debug_assertions)]
        spans_reversed.iter().for_each(|span| assert!(!span.is_empty()));

        #[cfg(any(test, feature = "std"))]
        VIEW_CREATED_SPANS.with(|x| x.observe(spans_reversed.len()));

        let len = spans_reversed.iter().fold(0_usize, |acc, span: &Span| {
            acc.checked_add(span.len() as usize)
                .expect("attempted to create a BytesView larger than usize::MAX bytes")
        });

        Self {
            identity: BufferIdentity::new(),
            spans_reversed,
            len,
        }
    }

    /// Concatenates existing views zero-copy into one combined view.
    ///
    /// # Panics
    ///
    /// Panics if the combined byte length exceeds `usize::MAX`.
    pub fn from_views<I>(views: I) -> Self
    where
        I: IntoIterator<Item = Self>,
        <I as IntoIterator>::IntoIter: iter::DoubleEndedIterator,
    {
        let spans_reversed: SmallVec<_> = views.into_iter().rev().flat_map(|view| view.spans_reversed).collect();
        Self::from_spans_reversed(spans_reversed)
    }

    pub(crate) fn into_spans_reversed(self) -> SmallVec<[Span; MAX_INLINE_SPANS]> {
        self.spans_reversed
    }

    /// Number of bytes remaining in the view.
    #[must_use]
    #[inline]
    pub fn len(&self) -> usize {
        debug_assert_eq!(self.len, self.spans_reversed.iter().map(|x| x.len() as usize).sum::<usize>());
        self.len
    }

    /// Whether the view contains zero bytes.
    #[must_use]
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a [`MemoryGuard`] pinning this view's memory.
    pub fn extend_lifetime(&self) -> MemoryGuard {
        MemoryGuard::new(self.spans_reversed.iter().map(Span::handle).cloned())
    }

    /// Returns a sub-range of this view zero-copy.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds.
    #[must_use]
    pub fn range<R>(&self, range: R) -> Self
    where
        R: RangeBounds<usize>,
    {
        self.range_checked(range).expect("provided range out of view bounds")
    }

    /// Returns a sub-range zero-copy, or `None` if out of bounds.
    #[must_use]
    #[expect(clippy::missing_panics_doc, reason = "only unreachable internal invariant panics")]
    pub fn range_checked<R>(&self, range: R) -> Option<Self>
    where
        R: RangeBounds<usize>,
    {
        let bytes_until_range = match range.start_bound() {
            Bound::Included(&x) => x,
            Bound::Excluded(&x) => x.checked_add(1)?,
            Bound::Unbounded => 0,
        };

        let bytes_in_range = match range.end_bound() {
            Bound::Included(&x) => x.checked_add(1)?.checked_sub(bytes_until_range)?,
            Bound::Excluded(&x) => x.checked_sub(bytes_until_range)?,
            Bound::Unbounded => self.len().checked_sub(bytes_until_range)?,
        };

        let required_len = bytes_until_range
            .checked_add(bytes_in_range)
            .expect("offset into usize-bounded range cannot overflow");

        if required_len > self.len() {
            return None;
        }
        // #[gamma::skip(cond.always_false, tag = "optimization", reason = "Falling through with bytes_in_range == 0 yields an equivalent empty BytesView.")]
        if bytes_in_range == 0 {
            return Some(Self::new());
        }

        // #[gamma::skip(relational.le_to_lt, tag = "optimization", reason = "Single-span fast path falls through to the multi-span loop with identical result.")]
        if let Some(first) = self.spans_reversed.last()
            && required_len <= first.len() as usize
        {
            #[expect(clippy::cast_possible_truncation, reason = "required_len <= first.len() <= BlockSize::MAX")]
            let (start, end) = (bytes_until_range as BlockSize, required_len as BlockSize);
            // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "optimization", reason = "SmallVec inline capacity exceeds 2, so capacity hint 0/1/2 allocates identically.")]
            let mut spans_reversed = SmallVec::with_capacity(1);
            spans_reversed.push(first.slice(start..end));
            return Some(Self {
                identity: BufferIdentity::new(),
                spans_reversed,
                len: bytes_in_range,
            });
        }

        let mut spans_until_range: usize = 0;
        let mut spans_in_range: usize = 0;
        let mut bytes_to_skip_in_first_relevant_span: BlockSize = 0;
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "bytes_to_leave_in_last_relevant_span is overwritten on the first relevant span before being read.")]
        let mut bytes_to_leave_in_last_relevant_span: BlockSize = 0;

        {
            let mut pass1_bytes_until_range = bytes_until_range;
            let mut pass1_bytes_in_range = bytes_in_range;

            for span in self.spans_reversed.iter().rev() {
                let bytes_in_span = span.len();
                let bytes_in_span_usize = bytes_in_span as usize;

                // #[gamma::skip(logical.and_remove_left, relational.gt_to_ge, tag = "equivalent", reason = "Non-empty spans have bytes_in_span_usize > 0, so bytes_in_span_usize <= 0 is always false when pass1_bytes_until_range == 0.")]
                if pass1_bytes_until_range > 0 && bytes_in_span_usize <= pass1_bytes_until_range {
                    spans_until_range = spans_until_range.checked_add(1).expect("span count fits usize");
                    pass1_bytes_until_range = pass1_bytes_until_range
                        .checked_sub(bytes_in_span_usize)
                        .expect("guarded by <= check");
                    continue;
                }

                bytes_to_leave_in_last_relevant_span = bytes_in_span;
                let skip_bs: BlockSize = pass1_bytes_until_range.try_into().expect("offset inside span fits BlockSize");

                if pass1_bytes_until_range != 0 {
                    bytes_to_skip_in_first_relevant_span = skip_bs;
                }

                #[expect(clippy::cast_possible_truncation, reason = "guarded by min() with BlockSize")]
                let relevant_bytes_in_span =
                    ((bytes_in_span.checked_sub(skip_bs).expect("skip within span") as usize).min(pass1_bytes_in_range)) as BlockSize;

                bytes_to_leave_in_last_relevant_span = bytes_to_leave_in_last_relevant_span
                    .checked_sub(relevant_bytes_in_span)
                    .expect("relevant bytes fit within span remainder");

                spans_in_range = spans_in_range.checked_add(1).expect("span count fits usize");
                pass1_bytes_until_range = 0;
                pass1_bytes_in_range = pass1_bytes_in_range
                    .checked_sub(relevant_bytes_in_span as usize)
                    .expect("guarded by min()");

                if pass1_bytes_in_range == 0 {
                    break;
                }
            }
        }

        let relevant_spans = self.spans_reversed.iter().rev().skip(spans_until_range).take(spans_in_range);
        let mut bytes_remaining_in_range = bytes_in_range;
        let mut slice_spans = SmallVec::with_capacity(spans_in_range);

        for span in relevant_spans.rev() {
            let usable = span
                .len()
                .checked_sub(bytes_to_leave_in_last_relevant_span)
                .expect("leave count within span");
            bytes_to_leave_in_last_relevant_span = 0;

            #[expect(clippy::cast_possible_truncation, reason = "guarded by min() with BlockSize")]
            let max_take = (usable as usize).min(bytes_remaining_in_range) as BlockSize;
            let start = if bytes_remaining_in_range <= max_take as usize {
                bytes_to_skip_in_first_relevant_span
            } else {
                0
            };
            bytes_remaining_in_range = bytes_remaining_in_range.checked_sub(max_take as usize).expect("guarded by min()");
            let end = start.checked_add(max_take).expect("slice end within BlockSize");
            slice_spans.push(span.slice(start..end));
        }

        Some(Self {
            identity: BufferIdentity::new(),
            spans_reversed: slice_spans,
            len: bytes_in_range,
        })
    }

    /// Calls `f` on each slice in order, consuming the view.
    pub fn consume_all_slices<F>(&mut self, mut f: F)
    where
        F: FnMut(&[u8]),
    {
        while !self.is_empty() {
            let slice = self.first_slice();
            f(slice);
            // #[gamma::skip(stmt.delete_call, expr.decrement, tag = "oom", reason = "Failing to advance by the full slice length loops endlessly and exhausts memory in collecting callers.")]
            self.advance(slice.len());
        }
    }

    /// Returns the first contiguous byte slice, or `&[]` if empty.
    #[must_use]
    #[inline]
    pub fn first_slice(&self) -> &[u8] {
        self.spans_reversed.last().map_or::<&[u8], _>(&[], |span| span)
    }

    /// Iterates over all contiguous byte slices in logical order.
    #[inline]
    pub fn slices(&self) -> Slices<'_> {
        Slices::new(self)
    }

    /// Copies all bytes into a new [`Vec<u8>`].
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.len());
        for slice in self.slices() {
            bytes.extend_from_slice(slice);
        }
        bytes
    }

    /// Detaches and returns the first `len` bytes as a new [`BytesView`].
    ///
    /// Advances `self` past the detached prefix. Whole leading spans are moved by
    /// value with zero atomic reference-count operations; only a span split across
    /// the boundary clones its backing handle.
    ///
    /// # Example
    ///
    /// ```
    /// # use bytesbuf::BytesView;
    /// let mut view = BytesView::from_static(b"HDR!payload");
    /// let header = view.get_bytes(4);
    /// assert_eq!(header, b"HDR!");
    /// assert_eq!(view, b"payload");
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `len > self.len()`. Use [`get_bytes_checked`](Self::get_bytes_checked)
    /// for a fallible alternative.
    #[must_use]
    #[inline]
    pub fn get_bytes(&mut self, len: usize) -> Self {
        self.get_bytes_checked(len)
            .expect("requested byte count exceeds remaining view length")
    }

    /// Detaches and returns the first `len` bytes as a new [`BytesView`], or `None` if short.
    ///
    /// Returns `None` without modifying `self` if `len > self.len()`. Whole leading
    /// spans are moved by value with zero atomic reference-count operations.
    #[must_use]
    #[expect(clippy::missing_panics_doc, reason = "only internal length invariants are checked")]
    pub fn get_bytes_checked(&mut self, len: usize) -> Option<Self> {
        if len > self.len {
            return None;
        }
        // #[gamma::skip(cond.always_false, tag = "optimization", reason = "Falling through with len == 0 skips the loop and returns an equivalent empty BytesView.")]
        if len == 0 {
            return Some(Self::new());
        }
        // #[gamma::skip(cond.always_false, tag = "optimization", reason = "Move-whole fast path falls through to the span-popping loop producing an identical view.")]
        if len == self.len {
            return Some(core::mem::take(self));
        }

        let mut out_spans_in_order: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::new_const();
        let mut remaining = len;

        // #[gamma::skip(relational.gt_to_ge, tag = "oom", reason = "Replacing remaining > 0 with >= 0 loops infinitely and exhausts memory.")]
        while remaining > 0 {
            let front_len = self
                .spans_reversed
                .last()
                .expect("remaining <= self.len guarantees a front span exists")
                .len() as usize;

            // #[gamma::skip(relational.le_to_lt, tag = "optimization", reason = "Zero-atomic whole-span pop fast path; partial branch splits a full slice when front_len == remaining.")]
            if front_len <= remaining {
                // Move the entire span by value with zero atomic operations.
                let span = self.spans_reversed.pop().expect("checked non-empty above");
                out_spans_in_order.push(span);
                remaining = remaining.wrapping_sub(front_len);
            } else {
                #[expect(clippy::cast_possible_truncation, reason = "remaining < front_len <= BlockSize::MAX")]
                let split = remaining as BlockSize;
                let front = self.spans_reversed.last_mut().expect("checked non-empty above");
                out_spans_in_order.push(front.slice(0..split));
                // SAFETY: `remaining < front_len` stays strictly inside the span.
                unsafe {
                    front.advance(remaining);
                }
                // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "usize::default() is 0.")]
                remaining = 0;
            }
        }

        out_spans_in_order.reverse();
        self.len = self.len.wrapping_sub(len);

        Some(Self {
            identity: BufferIdentity::new(),
            spans_reversed: out_spans_in_order,
            len,
        })
    }

    /// Removes the first `count` bytes from the front of the view.
    ///
    /// # Panics
    ///
    /// Panics if `count > self.len()`.
    pub fn advance(&mut self, mut count: usize) {
        self.len = self.len.checked_sub(count).expect("attempted to advance past end of the view");

        while count > 0 {
            let front = self
                .spans_reversed
                .last_mut()
                .expect("ran out of spans before advancing over their contents");
            let span_len = front.len() as usize;
            // #[gamma::skip(cond.always_true, relational.lt_to_le, tag = "oom", reason = "Leaving an exhausted span on the stack causes consume_all_slices to spin and exhaust memory.")]
            if count < span_len {
                // SAFETY: `count < span_len` stays within span bounds.
                unsafe { front.advance(count) };
                break;
            }
            self.spans_reversed.pop();
            count = count.wrapping_sub(span_len);
        }
    }

    #[inline]
    pub(crate) fn shrink_len(&mut self, amount: usize) {
        self.len = self.len.wrapping_sub(amount);
    }

    /// Appends another view to the end of this one zero-copy.
    ///
    /// # Panics
    ///
    /// Panics if combined length exceeds `usize::MAX`.
    pub fn append(&mut self, other: Self) {
        let new_len = self
            .len
            .checked_add(other.len)
            .expect("attempted to create a BytesView larger than usize::MAX bytes");
        if other.is_empty() {
            return;
        }
        if self.is_empty() {
            self.identity.replace(other.take_identity());
        } else {
            self.identity.clear();
        }
        self.len = new_len;
        self.spans_reversed.insert_many(0, other.spans_reversed);
    }

    /// Returns a new view concatenating `self` and `other` zero-copy.
    ///
    /// # Panics
    ///
    /// Panics if combined length exceeds `usize::MAX`.
    #[must_use]
    pub fn concat(&self, other: Self) -> Self {
        let mut new_view = self.clone();
        new_view.append(other);
        new_view
    }
}

#[cfg(any(test, feature = "seismograph"))]
impl seismograph_io::Buffer for BytesView {
    fn recording_state(&self) -> seismograph_io::BufferState {
        seismograph_io::BufferState::new(Some(self.identity.get_or_allocate()), self.len(), self.spans_reversed.len())
    }
}

impl Default for BytesView {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for BytesView {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }

        let mut self_span_idx = self.spans_reversed.len();
        let mut self_offset: usize = 0;
        let mut other_span_idx = other.spans_reversed.len();
        let mut other_offset: usize = 0;
        let mut remaining_bytes = self.len();

        while remaining_bytes > 0 {
            let self_span: &[u8] = &self.spans_reversed[self_span_idx - 1];
            let other_span: &[u8] = &other.spans_reversed[other_span_idx - 1];

            let self_slice = self_span.get(self_offset..).expect("offset always stays within span length");
            let other_slice = other_span.get(other_offset..).expect("offset always stays within span length");

            let comparison_len =
                NonZero::new(self_slice.len().min(other_slice.len())).expect("nonempty views always yield nonempty slices");

            if self_slice.get(..comparison_len.get()).expect("guarded by min()")
                != other_slice.get(..comparison_len.get()).expect("guarded by min()")
            {
                return false;
            }

            self_offset += comparison_len.get();
            if self_offset == self_span.len() {
                self_span_idx -= 1;
                // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "BlockSize::default() is 0.")]
                self_offset = 0;
            }

            other_offset += comparison_len.get();
            if other_offset == other_span.len() {
                other_span_idx -= 1;
                // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "BlockSize::default() is 0.")]
                other_offset = 0;
            }

            remaining_bytes = remaining_bytes
                .checked_sub(comparison_len.get())
                .expect("comparison_len <= remaining_bytes");
        }

        true
    }
}

impl PartialEq<[u8]> for BytesView {
    fn eq(&self, mut other: &[u8]) -> bool {
        if self.len() != other.len() {
            return false;
        }
        for span in self.spans_reversed.iter().rev() {
            let slice: &[u8] = span;
            let (head, tail) = other.split_at(slice.len());
            if slice != head {
                return false;
            }
            other = tail;
        }
        true
    }
}

impl PartialEq<BytesView> for [u8] {
    fn eq(&self, other: &BytesView) -> bool {
        other.eq(self)
    }
}

impl PartialEq<&[u8]> for BytesView {
    fn eq(&self, other: &&[u8]) -> bool {
        self.eq(*other)
    }
}

impl PartialEq<BytesView> for &[u8] {
    fn eq(&self, other: &BytesView) -> bool {
        other.eq(*self)
    }
}

impl<const LEN: usize> PartialEq<[u8; LEN]> for BytesView {
    fn eq(&self, other: &[u8; LEN]) -> bool {
        self.eq(other.as_slice())
    }
}

impl<const LEN: usize> PartialEq<BytesView> for [u8; LEN] {
    fn eq(&self, other: &BytesView) -> bool {
        other.eq(self.as_slice())
    }
}

impl<const LEN: usize> PartialEq<&[u8; LEN]> for BytesView {
    fn eq(&self, other: &&[u8; LEN]) -> bool {
        self.eq(other.as_slice())
    }
}

impl<const LEN: usize> PartialEq<BytesView> for &[u8; LEN] {
    fn eq(&self, other: &BytesView) -> bool {
        other.eq(self.as_slice())
    }
}

impl Eq for BytesView {}

const HASH_BLOCK_BYTES: usize = 64;

impl Hash for BytesView {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len.hash(state);

        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Every read byte of block[..filled] is overwritten by copy_from_slice before hashing.")]
        let mut block = [0_u8; HASH_BLOCK_BYTES];
        let mut filled = 0_usize;

        for span in self.spans_reversed.iter().rev() {
            let mut remaining: &[u8] = span;
            while !remaining.is_empty() {
                // #[gamma::skip(cond.always_false, logical.and_remove_left, relational.eq_to_ne, literal.int_increment, relational.ge_to_gt, tag = "optimization", reason = "Direct full-block fast path emits the same state.write sequence as copying through block.")]
                if filled == 0 && remaining.len() >= HASH_BLOCK_BYTES {
                    let (full_block, rest) = remaining.split_at(HASH_BLOCK_BYTES);
                    state.write(full_block);
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Not advancing remaining turns the hash loop into an infinite loop.")]
                    remaining = rest;
                    // #[gamma::skip(loop.delete_continue, tag = "optimization", reason = "Falling through with updated remaining processes the same subsequent bytes identically.")]
                    continue;
                }

                // #[gamma::skip(expr.decrement, tag = "timeout", reason = "Taking remaining.len() - 1 leaves a 1-byte slice that never advances to empty.")]
                let take = (HASH_BLOCK_BYTES - filled).min(remaining.len());
                block[filled..filled + take].copy_from_slice(&remaining[..take]);
                filled += take;
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Not advancing remaining turns the hash loop into an infinite loop.")]
                remaining = &remaining[take..];

                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "Not flushing when filled reaches HASH_BLOCK_BYTES causes take == 0 and an infinite loop.")]
                if filled == HASH_BLOCK_BYTES {
                    state.write(&block);
                    filled = 0;
                }
            }
        }

        if filled > 0 {
            state.write(&block[..filled]);
        }
    }
}

/// Iterator over the byte slices of a [`BytesView`].
#[must_use]
#[derive(Debug, Clone)]
pub struct Slices<'s> {
    spans: &'s [Span],
}

impl<'s> Slices<'s> {
    #[inline]
    pub(crate) fn new(view: &'s BytesView) -> Self {
        Self {
            spans: &view.spans_reversed,
        }
    }
}

impl<'s> Iterator for Slices<'s> {
    type Item = &'s [u8];

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (last, rest) = self.spans.split_last()?;
        // #[gamma::skip(stmt.delete_assign, tag = "oom", reason = "Not advancing self.spans makes Slices an infinite iterator that exhausts memory on collect.")]
        self.spans = rest;
        Some(last)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.spans.len();
        (n, Some(n))
    }
}

impl DoubleEndedIterator for Slices<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        let (first, rest) = self.spans.split_first()?;
        self.spans = rest;
        Some(first)
    }
}

impl ExactSizeIterator for Slices<'_> {
    #[inline]
    fn len(&self) -> usize {
        self.spans.len()
    }
}

impl FusedIterator for Slices<'_> {}

#[cfg(any(test, feature = "std"))]
const SPAN_COUNT_BUCKETS: &[Magnitude] = &[0, 1, 2, 4, 8, 16, 32];

#[cfg(any(test, feature = "std"))]
std::thread_local! {
    static VIEW_CREATED_SPANS: Event = Event::builder()
        .name("bytesbuf_view_created_spans")
        .histogram(SPAN_COUNT_BUCKETS)
        .build();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_view_size_is_112_bytes_without_seismograph() {
        assert_eq!(size_of::<BytesView>(), 112 + size_of::<BufferIdentity>());
    }

    #[test]
    fn hash_write_sequence_is_segmentation_independent() {
        #[derive(Default)]
        struct RecordingHasher {
            writes: Vec<Vec<u8>>,
        }

        impl Hasher for RecordingHasher {
            fn finish(&self) -> u64 {
                0
            }

            fn write(&mut self, bytes: &[u8]) {
                self.writes.push(bytes.to_vec());
            }
        }

        for len in [
            0,
            1,
            HASH_BLOCK_BYTES - 1,
            HASH_BLOCK_BYTES,
            HASH_BLOCK_BYTES + 1,
            HASH_BLOCK_BYTES * 2,
            HASH_BLOCK_BYTES * 2 + 2,
        ] {
            let content: Vec<u8> = (0..=u8::MAX).cycle().take(len).collect();
            let mut expected = vec![len.to_ne_bytes().to_vec()];
            expected.extend(content.chunks(HASH_BLOCK_BYTES).map(<[u8]>::to_vec));

            for width in [len.max(1), 7, 63] {
                let view = BytesView::from_views(content.chunks(width).map(|part| BytesView::from(part.to_vec())));
                let mut hasher = RecordingHasher::default();
                view.hash(&mut hasher);
                assert_eq!(hasher.writes, expected);
                assert_eq!(hasher.finish(), 0);
            }
        }
    }

    #[test]
    fn chunked_slices_splits_static_buffer_into_ordered_spans() {
        let data: &'static [u8] = b"012345678";
        let ptr = NonNull::from(data).cast::<u8>();
        // SAFETY: `data` is `'static` and immutable.
        let view = unsafe { BytesView::from_handle_slices_with_limit::<4>(BlockHandle::static_handle(), ptr, data.len()) };
        assert_eq!(view, data);
        assert_eq!(view.slices().collect::<Vec<_>>(), [b"0123".as_slice(), b"4567", b"8"]);

        // Also exercise the single-span fast path (`len <= MAX_CHUNK`) on the same instantiation.
        // SAFETY: `data[..3]` is `'static` and immutable.
        let short = unsafe { BytesView::from_handle_slices_with_limit::<4>(BlockHandle::static_handle(), ptr, 3) };
        assert_eq!(short, b"012");
        assert_eq!(short.slices().len(), 1);
    }

    #[test]
    fn slices_exact_size_and_double_ended() {
        let view = BytesView::from_views([
            BytesView::from_static(b"aaa"),
            BytesView::from_static(b"bbb"),
            BytesView::from_static(b"ccc"),
        ]);
        let mut iter = view.slices();
        assert_eq!(iter.len(), 3);
        assert_eq!(iter.next(), Some(b"aaa".as_slice()));
        assert_eq!(iter.next_back(), Some(b"ccc".as_slice()));
        assert_eq!(iter.len(), 1);
        assert_eq!(iter.next(), Some(b"bbb".as_slice()));
        assert_eq!(iter.next(), None);
        assert_eq!(iter.next_back(), None);
    }
}
