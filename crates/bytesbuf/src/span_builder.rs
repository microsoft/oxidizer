// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::mem::MaybeUninit;
use core::num::NonZero;
use core::ptr::NonNull;
use core::slice;

use crate::Span;
use crate::block::{BlockHandle, BlockSize};

/// A 24-byte mutable span builder owning unfilled capacity and optional filled prefix
/// inside a memory block backed by a [`BlockHandle`].
#[derive(Debug)]
pub(crate) struct SpanBuilder {
    handle: BlockHandle,
    start: NonNull<MaybeUninit<u8>>,
    filled_bytes: BlockSize,
    available_bytes: BlockSize,
}

const _: () = assert!(core::mem::size_of::<SpanBuilder>() == 24);

impl SpanBuilder {
    /// Creates a span builder with exclusive ownership of `[start, start + len)`.
    ///
    /// # Safety
    ///
    /// The caller must guarantee exclusive writable ownership of `[start, start + len)`
    /// kept alive by `handle`.
    #[inline]
    pub(crate) const unsafe fn new(start: NonNull<MaybeUninit<u8>>, len: NonZero<BlockSize>, handle: BlockHandle) -> Self {
        Self {
            handle,
            start,
            filled_bytes: 0,
            available_bytes: len.get(),
        }
    }

    #[inline]
    pub(crate) const fn len(&self) -> BlockSize {
        self.filled_bytes
    }

    #[inline]
    pub(crate) const fn is_empty(&self) -> bool {
        self.filled_bytes == 0
    }

    #[inline]
    pub(crate) const fn remaining_capacity(&self) -> usize {
        self.available_bytes as usize
    }

    /// Consumes `len` filled bytes from the front, cloning the underlying [`BlockHandle`].
    pub(crate) fn consume(&mut self, len: NonZero<BlockSize>) -> Span {
        assert!(len.get() <= self.len());
        // SAFETY: `len <= self.filled_bytes` guarantees the prefix is initialized.
        let span = unsafe { Span::new(self.start.cast(), len.get(), self.handle.clone()) };
        self.filled_bytes = self.filled_bytes.wrapping_sub(len.get());
        // SAFETY: Advancing past `len` stays within `[start, start + filled_bytes + available_bytes]`.
        self.start = unsafe { self.start.add(len.get() as usize) };
        span
    }

    /// Converts this builder directly into a [`Span`] covering all filled bytes by moving
    /// its [`BlockHandle`] with zero atomic reference-count operations.
    ///
    /// Drops any remaining unfilled capacity.
    #[inline]
    pub(crate) fn into_span(self) -> Span {
        // SAFETY: `[self.start, self.start + self.filled_bytes)` is initialized and
        // `self.handle` is transferred by value.
        unsafe { Span::new(self.start.cast(), self.filled_bytes, self.handle) }
    }

    /// Creates a [`Span`] over the filled bytes without consuming them.
    #[inline]
    pub(crate) fn peek(&self) -> Span {
        // SAFETY: `[self.start, self.start + self.filled_bytes)` is initialized.
        unsafe { Span::new(self.start.cast(), self.filled_bytes, self.handle.clone()) }
    }

    #[inline]
    pub(crate) const fn handle(&self) -> &BlockHandle {
        &self.handle
    }

    /// Returns a mutable slice over the unfilled tail of this span builder.
    #[inline]
    pub(crate) fn unfilled_slice_mut(&mut self) -> &mut [MaybeUninit<u8>] {
        // SAFETY: `filled_bytes` stays within the owned block region.
        let available_start = unsafe { self.start.add(self.filled_bytes as usize) };
        // SAFETY: `&mut self` guarantees exclusive access to the unfilled tail of length `available_bytes`.
        unsafe { slice::from_raw_parts_mut(available_start.as_ptr(), self.available_bytes as usize) }
    }

    /// Marks `len` bytes at the start of the unfilled region as initialized.
    ///
    /// # Safety
    ///
    /// `len <= self.remaining_capacity()` and those `len` bytes must have been initialized.
    #[inline]
    pub(crate) unsafe fn advance(&mut self, len: usize) {
        debug_assert!(
            len <= self.remaining_capacity(),
            "cannot advance SpanBuilder past remaining capacity"
        );

        #[expect(clippy::cast_possible_truncation, reason = "guaranteed by safety requirements")]
        let count = len as BlockSize;
        self.available_bytes = self.available_bytes.wrapping_sub(count);
        self.filled_bytes = self.filled_bytes.wrapping_add(count);
    }

    /// Splits off `count` bytes of available capacity from the end of this builder.
    pub(crate) fn split_off_available(&mut self, count: NonZero<BlockSize>) -> Self {
        assert!(count.get() as usize <= self.remaining_capacity());
        let keep = self.available_bytes.wrapping_sub(count.get());
        // SAFETY: `filled_bytes + keep <= filled_bytes + available_bytes` stays within the block.
        let new_start = unsafe { self.start.add(self.filled_bytes.wrapping_add(keep) as usize) };
        self.available_bytes = keep;
        Self {
            handle: self.handle.clone(),
            start: new_start,
            filled_bytes: 0,
            available_bytes: count.get(),
        }
    }
}

// SAFETY: `BlockHandle` is `Send` and this builder uniquely owns its mutable tail.
unsafe impl Send for SpanBuilder {}
// SAFETY: Shared references do not mutate the builder's memory.
unsafe impl Sync for SpanBuilder {}

#[cfg(test)]
mod tests {
    use static_assertions::assert_impl_all;

    use super::*;

    assert_impl_all!(SpanBuilder: Send, Sync);

    #[test]
    fn span_builder_size_is_24_bytes() {
        assert_eq!(size_of::<SpanBuilder>(), 24);
    }
}
