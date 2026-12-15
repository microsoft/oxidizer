// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`LocalVec::splice`] and its [`LocalSplice`] iterator.

use core::fmt;
use core::iter::FusedIterator;
use core::ops::RangeBounds;

use allocator_api2::alloc::Allocator;

use super::LocalVec;

impl<'a, T, A: Allocator + Clone> LocalVec<'a, T, A> {
    /// Replace the elements in `range` with `replace_with`'s contents.
    ///
    /// Returns an iterator over the removed elements. Mirrors
    /// [`std::vec::Vec::splice`], including its **lazy** semantics: the removal
    /// is finalized and the replacement inserted when the returned [`LocalSplice`]
    /// is dropped, and `replace_with` is consumed then. The work is done in
    /// the vector's own arena storage with no temporary heap allocation.
    ///
    /// # Panics
    ///
    /// Panics if the start of the range is greater than the end, or if the end
    /// is greater than `len`.
    ///
    /// Because the replacement is inserted lazily when the returned [`LocalSplice`]
    /// is dropped, that drop also panics if the backing allocator fails while
    /// growing the vector to hold the replacement elements.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2, 3]);
    /// let removed: std::vec::Vec<_> = values.splice(1..2, [4, 5]).collect();
    /// assert_eq!(removed, [2]);
    /// assert_eq!(values.as_slice(), &[1, 4, 5, 3]);
    /// ```
    pub fn splice<R, I>(&mut self, range: R, replace_with: I) -> LocalSplice<'_, 'a, I::IntoIter, A>
    where
        R: RangeBounds<usize>,
        I: IntoIterator<Item = T>,
    {
        LocalSplice {
            drain: self.drain(range),
            replace_with: replace_with.into_iter(),
        }
    }
}

/// Iterator over the elements removed by [`LocalVec::splice`].
///
/// Yields the removed elements (double-ended). The replacement is inserted
/// when this iterator is dropped.
/// ```
/// use multitude::LocalArena;
/// use multitude::vec::LocalSplice;
///
/// let arena = LocalArena::new();
/// let mut values = arena.alloc_vec();
/// values.extend_from_slice([1, 2]);
/// let mut splice: LocalSplice<'_, '_, _, _> = values.splice(..1, [3]);
/// assert_eq!(splice.next(), Some(1));
/// ```
pub struct LocalSplice<'d, 'a, I: Iterator, A: Allocator + Clone> {
    drain: super::LocalDrain<'d, 'a, I::Item, A>,
    replace_with: I,
}

impl<I: Iterator, A: Allocator + Clone> fmt::Debug for LocalSplice<'_, '_, I, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalSplice").field("remaining", &self.drain.len()).finish()
    }
}

impl<I: Iterator, A: Allocator + Clone> Iterator for LocalSplice<'_, '_, I, A> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        self.drain.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.drain.size_hint()
    }
}

impl<I: Iterator, A: Allocator + Clone> DoubleEndedIterator for LocalSplice<'_, '_, I, A> {
    fn next_back(&mut self) -> Option<I::Item> {
        self.drain.next_back()
    }
}

impl<I: Iterator, A: Allocator + Clone> ExactSizeIterator for LocalSplice<'_, '_, I, A> {}
impl<I: Iterator, A: Allocator + Clone> FusedIterator for LocalSplice<'_, '_, I, A> {}

impl<I: Iterator, A: Allocator + Clone> Drop for LocalSplice<'_, '_, I, A> {
    fn drop(&mut self) {
        // 1. Discard any removed elements the caller didn't consume.
        self.drain.by_ref().for_each(drop);

        // 2. Close the gap so the vector is contiguous (`[0, insert_at) ++
        //    tail`); `insert_at` is where the replacement goes.
        // SAFETY: step 1 fully consumed the drained range.
        let (mut vec_ptr, insert_at) = unsafe { self.drain.close_tail() };
        // SAFETY: the source vector is live and uniquely borrowed through the
        // drain for the duration of this drop.
        let vec = unsafe { vec_ptr.as_mut() };

        // 3. Append the replacement after the tail (growing in place in the
        //    arena, which preserves the contiguous `[0, len)` prefix), then
        //    rotate it in front of the tail: `tail ++ repl` -> `repl ++ tail`.
        let before = vec.len();
        for item in self.replace_with.by_ref() {
            vec.push(item);
        }
        // `rotate_right(0)` is a no-op when the replacement was empty.
        let added = vec.len() - before;
        vec.as_mut_slice()[insert_at..].rotate_right(added);
    }
}
