// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `LocalVec::drain` and its iterator.

use core::any::type_name;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::ops::{Bound, RangeBounds};
use core::ptr::{self, NonNull};
use core::{fmt, mem, slice};

use allocator_api2::alloc::Allocator;

use crate::vec::LocalVec;

impl<'a, T, A: Allocator + Clone> LocalVec<'a, T, A> {
    /// Remove the elements in `range` and return an iterator over them.
    ///
    /// Mirrors [`std::vec::Vec::drain`], including its **lazy** semantics: the
    /// removal is finalized when the returned [`LocalDrain`] is dropped (the
    /// surviving tail is shifted into the gap then). The work happens entirely
    /// within the vector's own arena storage — there is no temporary heap
    /// allocation. Forgetting the [`LocalDrain`] leaves the vector truncated at
    /// the range start, does not restore the surviving tail, and does not drop
    /// removed elements that have not been yielded. Elements already yielded
    /// remain owned by the caller.
    ///
    /// # Panics
    ///
    /// Panics if the start of the range is greater than the end, or if the
    /// end is greater than `len`.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2, 3]);
    /// let removed: std::vec::Vec<_> = values.drain(1..).collect();
    /// assert_eq!(removed, [2, 3]);
    /// assert_eq!(values.as_slice(), &[1]);
    /// ```
    pub fn drain<R: RangeBounds<usize>>(&mut self, range: R) -> LocalDrain<'_, 'a, T, A> {
        let len = self.buf.len();
        let start = match range.start_bound() {
            Bound::Included(&i) => i,
            Bound::Excluded(&i) => i.checked_add(1).expect("drain: start bound overflows usize"),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&i) => i.checked_add(1).expect("drain: end bound overflows usize"),
            Bound::Excluded(&i) => i,
            Bound::Unbounded => len,
        };
        assert!(start <= end, "drain: start > end");
        assert!(end <= len, "drain: end > len");

        // SAFETY: `start <= end <= len`. Lowering the length to `start` moves
        // the drained range and the tail out of the vector's view so a leaked
        // `LocalDrain` leaks them instead of double-dropping; the tail is restored
        // in `LocalDrain::drop`. `[start, end)` is initialized, so the shared slice
        // and `vec` raw pointer are valid.
        unsafe {
            self.buf.set_len(start);
            let drained = slice::from_raw_parts(self.buf.as_ptr().add(start), end - start);
            LocalDrain {
                tail_start: end,
                tail_len: len - end,
                iter: drained.iter(),
                vec: NonNull::from(self),
                _marker: PhantomData,
            }
        }
    }
}

/// Draining iterator returned from [`LocalVec::drain`].
///
/// Yields the removed elements (double-ended); the surviving tail is restored
/// in place on drop.
///
/// This adapter is not [`UnwindSafe`](core::panic::UnwindSafe) because moving
/// it across an unwind boundary would transfer the exclusive recovery
/// operation. A shared reference is [`RefUnwindSafe`](core::panic::RefUnwindSafe)
/// when the element and allocator types provide that guarantee.
/// ```
/// use multitude::LocalArena;
/// use multitude::vec::LocalDrain;
///
/// let arena = LocalArena::new();
/// let mut values = arena.alloc_vec();
/// values.extend_from_slice([1, 2, 3]);
/// let mut drain: LocalDrain<'_, '_, i32, _> = values.drain(1..);
/// assert_eq!(drain.next(), Some(2));
/// ```
pub struct LocalDrain<'d, 'a, T, A: Allocator + Clone> {
    /// Index where the surviving tail begins in the source vector.
    tail_start: usize,
    /// Number of surviving tail elements to restore on drop.
    tail_len: usize,
    /// Iterator over the not-yet-yielded drained elements `[start, end)`.
    iter: slice::Iter<'d, T>,
    /// Source vector. Its length was lowered to the drain start, so these
    /// fields own the drained range and the tail until drop.
    vec: NonNull<LocalVec<'a, T, A>>,
    /// Ties `LocalDrain`'s variance and auto-traits to the exclusive `&'d mut LocalVec`
    /// borrow that produced it. Without this marker the `'d` lifetime would
    /// only appear behind the covariant `iter`/`vec` fields, leaving the borrow
    /// relationship implicit. The marker makes `LocalDrain` invariant in the
    /// borrowed `LocalVec` and inherit its `!Send`/`!Sync` (multitude's `LocalVec` is
    /// thread-affine), so a live `LocalDrain` can never migrate to another thread
    /// and restore the tail from there in `Drop`.
    _marker: PhantomData<&'d mut LocalVec<'a, T, A>>,
}

impl<T: fmt::Debug, A: Allocator + Clone> fmt::Debug for LocalDrain<'_, '_, T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).field("remaining", &self.iter.len()).finish()
    }
}

impl<T, A: Allocator + Clone> Iterator for LocalDrain<'_, '_, T, A> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        // SAFETY: each drained slot is yielded at most once; `ptr::read` moves
        // the element out and the slot is never read again.
        self.iter.next().map(|e| unsafe { ptr::read(e) })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<T, A: Allocator + Clone> DoubleEndedIterator for LocalDrain<'_, '_, T, A> {
    fn next_back(&mut self) -> Option<T> {
        // SAFETY: each drained slot is yielded at most once; `ptr::read` moves
        // the element out and the slot is never read again.
        self.iter.next_back().map(|e| unsafe { ptr::read(e) })
    }
}

impl<T, A: Allocator + Clone> ExactSizeIterator for LocalDrain<'_, '_, T, A> {}
impl<T, A: Allocator + Clone> FusedIterator for LocalDrain<'_, '_, T, A> {}

impl<'a, T, A: Allocator + Clone> LocalDrain<'_, 'a, T, A> {
    /// Move the surviving tail down to close the gap left by the drained range,
    /// restoring a contiguous vector, and disarm this `LocalDrain`'s own tail
    /// restoration. Returns the source vector and the index where the tail now
    /// begins (the [`LocalSplice`](crate::vec::LocalSplice) insertion point).
    ///
    /// # Safety
    ///
    /// All drained elements must already have been moved out (the iterator
    /// fully consumed); otherwise they are leaked.
    pub(super) unsafe fn close_tail(&mut self) -> (NonNull<LocalVec<'a, T, A>>, usize) {
        // SAFETY: `self.vec` is the live source vector whose length is the
        // drain start; `[tail_start, tail_start + tail_len)` is initialized.
        // Both copy endpoints are derived from one `as_mut_ptr` (write
        // provenance over the whole buffer), and `start <= tail_start` keeps
        // the move within bounds.
        unsafe {
            let vec = self.vec.as_mut();
            let start = vec.buf.len();
            // #[gamma::skip(cond.always_true, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.gt_to_ge, reason = "This runs before splice growth: both original tail endpoints remain within the unchanged buffer, so zero-length copies and overlapping self-copies are valid no-ops")]
            if self.tail_len > 0 && self.tail_start != start {
                let base = vec.as_mut_ptr();
                ptr::copy(base.add(self.tail_start).cast_const(), base.add(start), self.tail_len);
            }
            vec.buf.set_len(start + self.tail_len);
            self.tail_len = 0;
            // #[gamma::skip(stmt.delete_assign, reason = "The restored tail length is zero, so the stale start is never used by the later Drop path")]
            self.tail_start = start;
            (self.vec, start)
        }
    }
}

/// Restores the surviving tail even if dropping the remaining drained elements
/// panics.
struct TailGuard<'r, 'd, 'a, T, A: Allocator + Clone>(&'r mut LocalDrain<'d, 'a, T, A>);

impl<T, A: Allocator + Clone> Drop for TailGuard<'_, '_, '_, T, A> {
    fn drop(&mut self) {
        let d = &mut *self.0;
        // SAFETY: source vector is live; `start = vec.len` is the drain start;
        // `[tail_start, +tail_len)` is initialized; both copy endpoints share
        // one `as_mut_ptr` (write provenance) and the move stays in bounds.
        // `tail_len == 0` makes the copy and `set_len` no-ops.
        unsafe {
            let v = d.vec.as_mut();
            let start = v.buf.len();
            // #[gamma::skip(cond.always_true, reason = "The added equal-offset case copies the valid current vector prefix onto itself; ptr::copy permits identical endpoints, including zero length")]
            if d.tail_start != start {
                let base = v.as_mut_ptr();
                ptr::copy(base.add(d.tail_start).cast_const(), base.add(start), d.tail_len);
            }

            v.buf.set_len(start + d.tail_len);
        }
    }
}

impl<T, A: Allocator + Clone> Drop for LocalDrain<'_, '_, T, A> {
    fn drop(&mut self) {
        // Detach the remaining drained elements so the guard can take `&mut
        // self`; the guard restores the tail even if a destructor panics.
        let iter = mem::take(&mut self.iter);
        let drop_ptr = iter.as_slice().as_ptr();
        let drop_len = iter.len();
        let mut vec = self.vec;
        let _guard = TailGuard(self);
        // #[gamma::skip(cond.always_false, reason = "Calling drop_in_place for an empty slice is valid and leaves no elements to observe")]
        if drop_len == 0 {
            return;
        }
        // SAFETY: re-derive a write-provenance pointer to the remaining
        // drained elements from the vector itself (`drop_ptr` only supplies
        // the offset within the same buffer), and drop each exactly once.
        unsafe {
            let vec = vec.as_mut();
            let remaining = if mem::size_of::<T>() == 0 {
                vec.as_mut_ptr()
            } else {
                let offset = drop_ptr.offset_from_unsigned(vec.as_ptr());
                vec.as_mut_ptr().add(offset)
            };
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(remaining, drop_len));
        }
    }
}

#[cfg(test)]
mod tail_cleanup_tests {
    use crate::LocalArena;

    #[test]
    fn splice_growth_preserves_the_surviving_tail() {
        let arena = LocalArena::new();
        let mut values = arena.alloc_vec_with_capacity(3);
        values.extend([11_u32, 23, 37]);
        let removed: alloc::vec::Vec<_> = values.splice(1..2, [41, 43, 47]).collect();
        assert_eq!(removed, [23]);
        assert_eq!(values.as_slice(), [11, 41, 43, 47, 37]);
    }
}
