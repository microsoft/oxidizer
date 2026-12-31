// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::ops::{Bound, Deref, RangeBounds};
use core::ptr::NonNull;
use core::{fmt, slice};

use std_alloc::format;

use crate::block::{BlockHandle, BlockSize};

/// A 24-byte span of immutable bytes backed by a [`BlockHandle`].
#[derive(Clone)]
pub(crate) struct Span {
    handle: BlockHandle,
    start: NonNull<u8>,
    len: BlockSize,
}

const _: () = assert!(core::mem::size_of::<Span>() == 24);

impl Span {
    /// # Safety
    ///
    /// The caller must guarantee that the memory region referenced by `(start, len)`
    /// is initialized, immutable for the lifetime of `handle`, and kept alive by `handle`.
    #[inline]
    pub(crate) const unsafe fn new(start: NonNull<u8>, len: BlockSize, handle: BlockHandle) -> Self {
        Self { handle, start, len }
    }

    #[must_use]
    #[inline]
    pub(crate) const fn len(&self) -> BlockSize {
        self.len
    }

    #[must_use]
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns a sub-slice of the span.
    ///
    /// # Panics
    ///
    /// Panics if `range` is out of bounds.
    pub(crate) fn slice<R>(&self, range: R) -> Self
    where
        R: RangeBounds<BlockSize>,
    {
        self.slice_checked(range).expect("provided range is out of span bounds")
    }

    /// Returns a sub-slice of the span, or `None` if out of bounds.
    pub(crate) fn slice_checked<R>(&self, range: R) -> Option<Self>
    where
        R: RangeBounds<BlockSize>,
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

        let required_len = bytes_until_range.wrapping_add(bytes_in_range);
        if required_len > self.len {
            return None;
        }

        Some(Self {
            handle: self.handle.clone(),
            // SAFETY: Validated `bytes_until_range <= self.len` above.
            start: unsafe { self.start.add(bytes_until_range as usize) },
            len: bytes_in_range,
        })
    }

    #[inline]
    pub(crate) const fn handle(&self) -> &BlockHandle {
        &self.handle
    }

    /// Marks `len` bytes as consumed from the front of the span.
    ///
    /// # Safety
    ///
    /// `len` must be `<= self.len() as usize`.
    #[inline]
    pub(crate) unsafe fn advance(&mut self, len: usize) {
        #[expect(clippy::cast_possible_truncation, reason = "guaranteed by safety requirements")]
        let len_bs = len as BlockSize;
        self.len = self.len.wrapping_sub(len_bs);
        // SAFETY: `len <= self.len` stays within the valid backing allocation.
        self.start = unsafe { self.start.add(len) };
    }
}

impl Deref for Span {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `(start, len)` is initialized immutable memory kept alive by `self.handle`.
        unsafe { slice::from_raw_parts(self.start.as_ptr(), self.len as usize) }
    }
}

impl AsRef<[u8]> for Span {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl fmt::Debug for Span {
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug_struct = f.debug_struct("Span");
        debug_struct.field("start", &self.start).field("len", &self.len);
        if self.len >= 4 {
            debug_struct.field(
                "first_four_bytes",
                &format!("{:02x}{:02x}{:02x}{:02x}", self[0], self[1], self[2], self[3]),
            );
        }
        debug_struct.field("handle", &self.handle).finish()
    }
}

// SAFETY: `BlockHandle` is `Send` and the slice bytes are immutable.
unsafe impl Send for Span {}
// SAFETY: `BlockHandle` is `Sync` and the slice bytes are immutable.
unsafe impl Sync for Span {}

#[cfg(test)]
mod tests {
    use static_assertions::assert_impl_all;

    use super::*;

    assert_impl_all!(Span: Send, Sync);

    #[test]
    fn span_size_is_24_bytes() {
        assert_eq!(size_of::<Span>(), 24);
    }

    #[test]
    fn slice_checked_handles_all_bound_kinds_and_out_of_bounds() {
        let data: &'static [u8] = b"abcdef";
        // SAFETY: `data` is `'static` and immutable.
        let span = unsafe { Span::new(NonNull::from(data).cast::<u8>(), 6, BlockHandle::static_handle()) };

        assert_eq!(
            &*span
                .slice_checked((Bound::<BlockSize>::Unbounded, Bound::<BlockSize>::Unbounded))
                .unwrap(),
            b"abcdef"
        );
        assert_eq!(&*span.slice_checked((Bound::Included(2), Bound::Unbounded)).unwrap(), b"cdef");
        assert_eq!(&*span.slice_checked((Bound::Unbounded, Bound::Included(3))).unwrap(), b"abcd");
        assert_eq!(&*span.slice_checked((Bound::Included(1), Bound::Excluded(4))).unwrap(), b"bcd");
        assert_eq!(&*span.slice_checked((Bound::Excluded(1), Bound::Included(4))).unwrap(), b"cde");
        assert_eq!(&*span.slice_checked((Bound::Excluded(1), Bound::Excluded(4))).unwrap(), b"cd");
        assert_eq!(&*span.slice_checked((Bound::Excluded(5), Bound::Unbounded)).unwrap(), b"");

        assert!(span.slice_checked((Bound::Included(0), Bound::Excluded(7))).is_none());
        assert!(span.slice_checked((Bound::Unbounded, Bound::Included(6))).is_none());
        assert!(span.slice_checked((Bound::Included(4), Bound::Excluded(2))).is_none());
        assert!(span.slice_checked((Bound::Included(4), Bound::Included(1))).is_none());
        assert!(span.slice_checked((Bound::Included(10), Bound::Unbounded)).is_none());
        assert!(span.slice_checked((Bound::Excluded(BlockSize::MAX), Bound::Unbounded)).is_none());
        assert!(span.slice_checked((Bound::Unbounded, Bound::Included(BlockSize::MAX))).is_none());
    }
}
