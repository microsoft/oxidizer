// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Stack-allocated byte buffer backed by uninitialized storage.
//!
//! Avoids zero-initializing large stack arrays (which triggers glibc ERMS
//! `rep stosb` on `x86_64` at `>= 2 KiB`) while exposing a completely safe API
//! to `coseva`.

use core::mem::MaybeUninit;
use core::{fmt, ptr, slice};

/// A fixed-capacity stack byte buffer whose initialized region is `start..len`.
///
/// # Invariants
///
/// - `start <= len <= N`.
/// - Every byte in `buf[start..len]` is initialized.
/// - Empty and prefix-gap constructors (`new`, `with_stack`)
///   and `clear` establish an empty range (`start == len <= N`).
/// - Appends (`push`, `extend_from_slice`) initialize written bytes within
///   `len..N` before advancing `len`.
/// - `fill_prefix` initializes every byte in `0..start` before resetting
///   `start` to `0`.
pub struct WriteBuf<const N: usize> {
    buf: [MaybeUninit<u8>; N],
    start: usize,
    len: usize,
}

impl<const N: usize> WriteBuf<N> {
    /// Creates an empty buffer with zeroed cursor (`start = 0, len = 0`).
    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub const fn new() -> Self {
        Self {
            buf: [MaybeUninit::uninit(); N],
            start: 0,
            len: 0,
        }
    }

    /// Runs the callback with an in-place stack buffer and a reserved prefix.
    ///
    /// Initializes `WriteBuf<N>` directly in its stack slot with `gap` leading
    /// bytes reserved for [`Self::fill_prefix`], so the caller never copies `N`
    /// uninitialized bytes across the stack.
    ///
    /// # Panics
    ///
    /// Panics if `gap > N`.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn with_stack<R>(gap: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        assert!(gap <= N, "prefix gap exceeds WriteBuf capacity");
        let mut slot = MaybeUninit::<Self>::uninit();
        let ptr = slot.as_mut_ptr();
        // SAFETY: `buf` is `[MaybeUninit<u8>; N]` which needs no initialization;
        // writing `start` and `len` fully initializes `WriteBuf<N>`.
        unsafe {
            ptr::addr_of_mut!((*ptr).start).write(gap);
            ptr::addr_of_mut!((*ptr).len).write(gap);
            f(slot.assume_init_mut())
        }
    }

    /// Total capacity in bytes.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Current write cursor (also the end of the initialized slice, including
    /// any reserved prefix gap).
    #[must_use]
    pub const fn write_offset(&self) -> usize {
        self.len
    }

    /// Start offset of the initialized slice.
    #[must_use]
    pub const fn start(&self) -> usize {
        self.start
    }

    /// Remaining writable bytes before capacity is reached.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        N - self.len
    }

    /// Whether no bytes lie in `start..len`.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == self.start
    }

    /// Appends a single byte.
    ///
    /// # Panics
    ///
    /// Panics if the buffer is full.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn push(&mut self, byte: u8) {
        assert!(self.len < N, "WriteBuf overflow");
        // SAFETY: `self.len < N`.
        unsafe {
            self.buf.as_mut_ptr().add(self.len).write(MaybeUninit::new(byte));
        }
        self.len += 1;
    }

    /// Appends `bytes` to the buffer.
    ///
    /// # Panics
    ///
    /// Panics if `bytes.len() > self.remaining()`.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        let count = bytes.len();
        assert!(count <= N - self.len, "WriteBuf overflow");
        // SAFETY: `self.len + count <= N`, and `bytes` cannot overlap `self.buf`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), self.buf.as_mut_ptr().cast::<u8>().add(self.len), count);
        }
        self.len += count;
    }

    /// Writes `prefix` into `0..prefix.len()`, which must match `self.start`,
    /// and resets `self.start` to `0`.
    ///
    /// # Panics
    ///
    /// Panics if `prefix.len() != self.start`.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub fn fill_prefix(&mut self, prefix: &[u8]) {
        assert_eq!(prefix.len(), self.start, "prefix length must match reserved gap");
        // SAFETY: `prefix.len() == self.start <= self.len <= N`.
        unsafe {
            ptr::copy_nonoverlapping(prefix.as_ptr(), self.buf.as_mut_ptr().cast::<u8>(), prefix.len());
        }
        self.start = 0;
    }

    /// Returns the initialized bytes in `start..len`.
    #[inline(always)]
    #[must_use]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: per `WriteBuf`'s type invariants, `self.start <= self.len <= N`
        // and every byte in `self.start..self.len` has been initialized.
        unsafe { slice::from_raw_parts(self.buf.as_ptr().cast::<u8>().add(self.start), self.len - self.start) }
    }

    /// Clears the buffer to `start = 0, len = 0`.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    pub const fn clear(&mut self) {
        self.start = 0;
        self.len = 0;
    }
}

impl<const N: usize> Default for WriteBuf<N> {
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hot-path primitive inlined across crate boundaries without LTO")]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> fmt::Debug for WriteBuf<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(core::any::type_name::<Self>())
            .field("start", &self.start())
            .field("write_offset", &self.write_offset())
            .field("capacity", &self.capacity())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod focused_tests;
