// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe "ticket" wrappers that turn raw [`InChunk`] storage into initialized
//! arena allocations.
//!
//! [`ChunkMutator`](super::chunk_mutator::ChunkMutator) creates tickets for reserved storage.
//! `init*` methods write values and return safe references.

use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use core::{mem, str};

use super::in_chunk::InChunk;

const FIXED_COPY_BYTES: usize = 64;

/// Unroll factor for the element-wise clone loop in
/// [`Uninit::init_clone_from_slice`].
///
/// Eight matches [`FIXED_COPY_BYTES`] for pointer-sized elements — one cache
/// line per unrolled step — which is wide enough for LLVM to emit inline
/// vector copies for trivially-cloneable `T` while keeping the scalar
/// remainder loop short.
const CLONE_UNROLL: usize = 8;

// The clone loop body writes out one clone site per unrolled step by hand, so
// the two must be changed together.
const _: () = assert!(
    CLONE_UNROLL == 8,
    "init_clone_from_slice spells out exactly CLONE_UNROLL clone sites"
);

/// Copies one cache-line-sized region without a dynamic `memcpy` dispatch.
///
/// # Safety
///
/// `dst` and `src` must be valid for [`FIXED_COPY_BYTES`] non-overlapping
/// bytes.
//
// `#[inline(never)]` is load-bearing: an isolated fixed-size body compiles to
// inline vector moves, whereas merging it with the dynamic fallback lets LLVM
// fold both into a libc `memcpy` call. Do not inline this or fuse it with the
// dynamic path without re-checking the generated code.
#[inline(never)]
unsafe fn copy_fixed_bytes_nonoverlapping(src: *const u8, dst: *mut u8) {
    // SAFETY: the caller guarantees both regions cover `FIXED_COPY_BYTES`.
    unsafe {
        ptr::copy_nonoverlapping(src.cast::<[u8; FIXED_COPY_BYTES]>(), dst.cast::<[u8; FIXED_COPY_BYTES]>(), 1);
    }
}

/// Copies bytes into non-overlapping storage, inlining common short lengths
/// instead of dispatching to dynamic `memcpy`.
///
/// # Safety
///
/// `dst` must be valid for writes of `len` bytes, `src` must be valid for reads
/// of `len` bytes, and the regions must not overlap.
#[inline]
// #[gamma::skip(match_arm.never_matches, reason = "Every specialized arm copies exactly len bytes, including zero; removing any one arm selects the identical default copy")]
pub(crate) unsafe fn copy_bytes_nonoverlapping(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: the caller guarantees readable/writable non-overlapping regions
    // for `len`; every match arm copies at most that exact byte count.
    unsafe {
        match len {
            0 => {}
            1 => ptr::copy_nonoverlapping(src, dst, 1),
            2 => ptr::copy_nonoverlapping(src, dst, 2),
            3 => ptr::copy_nonoverlapping(src, dst, 3),
            4 => ptr::copy_nonoverlapping(src, dst, 4),
            5 => ptr::copy_nonoverlapping(src, dst, 5),
            6 => ptr::copy_nonoverlapping(src, dst, 6),
            7 => ptr::copy_nonoverlapping(src, dst, 7),
            8 => ptr::copy_nonoverlapping(src, dst, 8),
            _ => ptr::copy_nonoverlapping(src, dst, len),
        }
    }
}

/// Storage reserved for a value (or slice) that has no drop requirements.
///
/// Created by [`ChunkMutator::try_alloc_uninit`](super::chunk_mutator::ChunkMutator::try_alloc_uninit)
/// or [`try_alloc_uninit_slice`](super::chunk_mutator::ChunkMutator::try_alloc_uninit_slice).
///
/// Dropping without initialization leaks the reservation until chunk teardown.
pub(crate) struct Uninit<'a, T: ?Sized> {
    ptr: InChunk<T>,
    _phantom: PhantomData<&'a mut T>,
}

impl<T: ?Sized> Uninit<'_, T> {
    #[inline]
    pub(super) fn new(ptr: InChunk<T>) -> Self {
        Self {
            ptr,
            _phantom: PhantomData,
        }
    }
}

impl<T: ?Sized> Uninit<'_, T> {
    /// Re-attach an `Uninit` ticket's lifetime parameter.
    ///
    /// # Safety
    ///
    /// Caller guarantees the reserved storage remains valid for `'b`.
    #[inline]
    pub(crate) unsafe fn rebind<'b>(self) -> Uninit<'b, T> {
        Uninit {
            ptr: self.ptr,
            _phantom: PhantomData,
        }
    }
}

impl<'a, T> Uninit<'a, T> {
    /// Writes `value` into the reserved storage and returns a mutable
    /// reference bound by the arena's lifetime.
    #[inline]
    pub(crate) fn init(self, value: T) -> &'a mut T {
        let ptr = self.init_raw(value);
        // SAFETY: `init_raw` returns a non-null pointer to an initialized
        // `T` whose storage lives for at least `'a`.
        unsafe { &mut *ptr.as_ptr() }
    }

    /// Same as [`init`](Self::init) but returns a raw pointer with no lifetime.
    #[inline]
    pub(crate) fn init_raw(self, value: T) -> NonNull<T> {
        let raw = self.ptr.as_ptr();
        // SAFETY:
        // - `raw` is non-null and aligned for `T` (InChunk invariant).
        // - For non-ZST `T`, `raw` points at `size_of::<T>()` bytes of
        //   valid, uninitialized in-chunk storage that the mutator
        //   reserved exactly for this ticket; for ZSTs no real storage is
        //   involved.
        // - We consume `self`, so no other reference to this slot exists.
        //   `ptr::write` does not drop a prior value (we never wrote one).
        unsafe {
            ptr::write(raw, value);
            NonNull::new_unchecked(raw)
        }
    }
}

impl<'a> Uninit<'a, [u8]> {
    /// Initializes the reserved byte slice by copying `src`'s bytes and
    /// returns a `&mut str` view of the copy.
    ///
    /// The reservation must have been made with `len == src.len()`; this is
    /// enforced by [`init_copy_from_slice`](Self::init_copy_from_slice)'s
    /// debug assertion.
    #[inline]
    pub(crate) fn init_copy_from_str(self, src: &str) -> &'a mut str {
        let dst = self.init_copy_from_slice(src.as_bytes());
        // SAFETY: `dst` is a byte-for-byte copy of `src.as_bytes()`, and
        // `src: &str` carries the invariant that its bytes are valid UTF-8.
        // No other reference to `dst` exists (it was just consumed from a
        // ticket).
        unsafe { str::from_utf8_unchecked_mut(dst) }
    }
}

impl<'a, T> Uninit<'a, [T]> {
    /// Initializes the reserved slice by copying from `src` and returns a
    /// mutable reference to it.
    ///
    /// `src` must have the same length as the slice reserved at allocation
    /// time; this is enforced by debug assertion.
    #[inline]
    pub(crate) fn init_copy_from_slice(self, src: &[T]) -> &'a mut [T]
    where
        T: Copy,
    {
        let mut slice_ptr = self.init_copy_from_slice_ptr(src);
        // SAFETY: `init_copy_from_slice_ptr` returned a fully-initialized
        // slice whose lifetime is `'a`.
        unsafe { slice_ptr.as_mut() }
    }

    /// Like [`Self::init_copy_from_slice`] but returns raw `NonNull<[T]>`.
    #[inline]
    pub(crate) fn init_copy_from_slice_ptr(self, src: &[T]) -> NonNull<[T]>
    where
        T: Copy,
    {
        let slice_ptr = self.ptr.as_non_null();
        let len = slice_ptr.len();
        debug_assert_eq!(src.len(), len, "init_copy_from_slice: source length must match reservation");
        // SAFETY: `slice_ptr` addresses the freshly reserved slice storage of
        // exactly `len` elements (debug-asserted to match `src.len()`); copying
        // `len` `Copy` elements from `src` fully initializes it. We deliberately
        // avoid `slice_ptr.as_mut()` so the returned `NonNull` retains chunk-wide
        // provenance (no narrow `&mut [T]` retag).
        unsafe {
            let dst = slice_ptr.as_ptr().cast::<T>();
            // #[gamma::skip(cond.always_false, reason = "The following generic copies write the same entire source payload when the fixed-width optimization is bypassed")]
            if mem::size_of_val(src) == FIXED_COPY_BYTES {
                // #[gamma::skip(call_result.default, reason = "The copy still executes and its result is unit")]
                copy_fixed_bytes_nonoverlapping(src.as_ptr().cast(), dst.cast());
            // #[gamma::skip(cond.always_false, reason = "The generic element copy writes the same len bytes for one-byte Copy elements")]
            } else if const { mem::size_of::<T>() == 1 } {
                // #[gamma::skip(call_result.default, reason = "The copy still executes and its result is unit")]
                copy_bytes_nonoverlapping(src.as_ptr().cast(), dst.cast(), len);
            } else {
                ptr::copy_nonoverlapping(src.as_ptr(), dst, len);
            }
        }
        slice_ptr
    }

    /// Initializes the reserved slice by cloning each element of `src` and
    /// returns a mutable reference to it. If any `T::clone` panics, all
    /// previously-cloned elements are dropped before the panic propagates.
    ///
    /// `src` must have the same length as the slice reserved at allocation
    /// time; this is enforced by debug assertion.
    #[inline]
    pub(crate) fn init_clone_from_slice(self, src: &[T]) -> &'a mut [T]
    where
        T: Clone,
    {
        let slice_ptr = self.ptr.as_non_null();
        let len = slice_ptr.len();
        debug_assert_eq!(src.len(), len, "init_clone_from_slice: source length must match reservation");
        // The `CLONE_UNROLL` clone sites are written out individually so LLVM
        // keeps them visible and emits inline vector copies for short
        // trivially-cloneable slices. Both a plain iterator loop and a
        // constant-trip-count inner loop over `CLONE_UNROLL` coalesce the
        // copies into out-of-line `memcpy` calls instead, so neither
        // simplification is safe to apply without re-checking the disassembly.
        // SAFETY: `dst` has `len` uninitialized `T` slots, `src` has the same
        // length, and the guard drops exactly the initialized prefix on panic.
        unsafe {
            let dst = slice_ptr.as_ptr().cast::<T>();
            let mut guard = InitGuard { dst, initialized: 0 };
            // #[gamma::skip(relational.ge_to_gt, reason = "The scalar tail clones the final full group in the same order and updates the same panic cleanup guard after each element")]
            while len - guard.initialized >= CLONE_UNROLL {
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
                let index = guard.initialized;
                dst.add(index).write((*src.as_ptr().add(index)).clone());
                guard.initialized += 1;
            }
            for value in &src[guard.initialized..] {
                let index = guard.initialized;
                dst.add(index).write(value.clone());
                guard.initialized += 1;
            }
            mem::forget(guard);
            core::slice::from_raw_parts_mut(dst, len)
        }
    }

    /// Initializes the reserved slice by calling `f(i)` for each index
    /// `i` in `0..len`. If `f` panics, all already-initialized elements
    /// are dropped before the panic propagates.
    #[inline]
    pub(crate) fn init_with<F>(self, f: F) -> &'a mut [T]
    where
        F: FnMut(usize) -> T,
    {
        let mut slice_ptr = self.init_with_ptr(f);
        // SAFETY: `init_with_ptr` returned a fully-initialized slice
        // whose lifetime is the `'a` of `self`.
        unsafe { slice_ptr.as_mut() }
    }

    /// Like [`Self::init_with`] but returns raw `NonNull<[T]>` to preserve
    /// chunk-wide provenance for smart-pointer header recovery.
    #[inline]
    pub(crate) fn init_with_ptr<F>(self, mut f: F) -> NonNull<[T]>
    where
        F: FnMut(usize) -> T,
    {
        let slice_ptr = self.ptr.as_non_null();
        let len = slice_ptr.len();
        // SAFETY:
        // - Destination is `len` aligned uninitialized `T` slots (InChunk
        //   invariant); writes do not drop prior values.
        // - `InitGuard` drops any partially-initialized prefix if `f`
        //   panics, so the storage never leaks initialized `T`s.
        // - We consume `self`, so no other reference to the destination
        //   exists.
        unsafe {
            let dst = slice_ptr.as_ptr().cast::<T>();
            let mut guard = InitGuard { dst, initialized: 0 };
            while guard.initialized < len {
                dst.add(guard.initialized).write(f(guard.initialized));
                guard.initialized += 1;
            }
            // Drop the callback while `guard` is still armed so a panic in
            // `f`'s destructor drops every initialized element instead of
            // leaking them.
            drop(f);
            mem::forget(guard);
        }
        slice_ptr
    }

    /// Initializes the reserved slice by pulling `len` values from
    /// `iter`. Panics if `iter` yields fewer elements than the
    /// reservation; in that case, already-initialized elements are
    /// dropped before the panic propagates.
    #[inline]
    pub(crate) fn init_from_iter<I>(self, iter: I) -> &'a mut [T]
    where
        I: Iterator<Item = T>,
    {
        let mut slice_ptr = self.init_from_iter_ptr(iter);
        // SAFETY: `init_from_iter_ptr` returned a fully-initialized slice
        // whose lifetime is `'a`.
        unsafe { slice_ptr.as_mut() }
    }

    /// Like [`Self::init_from_iter`] but returns the raw `NonNull<[T]>`
    /// with chunk-wide provenance. See [`Uninit::init_with_ptr`] for the
    /// rationale.
    #[inline]
    pub(crate) fn init_from_iter_ptr<I>(self, mut iter: I) -> NonNull<[T]>
    where
        I: Iterator<Item = T>,
    {
        self.init_with_ptr(move |_| {
            iter.next()
                .expect("iterator yielded fewer elements than ExactSizeIterator::len() reported")
        })
    }

    /// Consumes this slice ticket and returns the raw start pointer plus
    /// capacity; caller tracks initialization and drops.
    ///
    /// Used by growable containers filled incrementally.
    #[inline]
    pub(crate) fn into_raw_buffer(self) -> (NonNull<T>, usize) {
        let slice_ptr = self.ptr.as_non_null();
        let len = slice_ptr.len();
        (slice_ptr.cast::<T>(), len)
    }
}

/// Drops the initialized prefix if slice initialization panics.
struct InitGuard<T> {
    dst: *mut T,
    initialized: usize,
}

impl<T> Drop for InitGuard<T> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `dst[..initialized]` were each written by a successful
        // producer call above; no other references to those slots exist
        // (the parent ticket was consumed and the destination is in
        // exclusively-held chunk storage).
        unsafe {
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(self.dst, self.initialized));
        }
    }
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn copy_exact_length_and_destination_canaries() {
        let source = core::array::from_fn::<_, 160, _>(|index| u8::try_from(index).unwrap());
        for len in 0..=80 {
            let mut destination = [0xa5; 160];
            // SAFETY: the separate arrays provide readable/writable storage
            // for every tested length, with untouched guard bytes on both sides.
            unsafe { copy_bytes_nonoverlapping(source.as_ptr().wrapping_add(1), destination.as_mut_ptr().wrapping_add(1), len) };
            assert_eq!(&destination[1..=len], &source[1..=len]);
            assert_eq!(destination[0], 0xa5);
            assert!(destination[1 + len..].iter().all(|byte| *byte == 0xa5));
        }
        let mut destination = [0xa5; 160];
        // SAFETY: each array covers the non-overlapping 64-byte copy plus guards.
        unsafe { copy_fixed_bytes_nonoverlapping(source.as_ptr().wrapping_add(1), destination.as_mut_ptr().wrapping_add(1)) };
        assert_eq!(&destination[1..65], &source[1..65]);
        assert_eq!(destination[0], 0xa5);
        assert!(destination[65..].iter().all(|byte| *byte == 0xa5));
    }
}
