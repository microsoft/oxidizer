// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`LocalVec::splice`] and its [`LocalSplice`] iterator.

use core::any::type_name;
use core::fmt;
use core::iter::FusedIterator;
use core::ops::RangeBounds;

use allocator_api2::alloc::Allocator;

use crate::vec::{LocalDrain, LocalVec};

impl<'a, T, A: Allocator + Clone> LocalVec<'a, T, A> {
    /// Replace the elements in `range` with `replace_with`'s contents.
    ///
    /// Returns an iterator over the removed elements. Mirrors
    /// [`std::vec::Vec::splice`], including its **lazy** semantics: the removal
    /// is finalized and the replacement inserted when the returned
    /// [`LocalSplice`] is dropped. `replace_with` is converted to an iterator
    /// immediately, but its elements are pulled only while the adapter is
    /// dropped. The work is done in the vector's own arena storage with no
    /// temporary heap allocation.
    ///
    /// If iteration or allocation panics, elements already accepted from the
    /// replacement remain inserted; the operation does not roll them back.
    ///
    /// Forgetting the adapter skips replacement iteration and splice cleanup
    /// and leaves the replacement iterator and its remaining values
    /// unconsumed. The removed range then follows [`LocalVec::drain`].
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
///
/// This adapter is not [`UnwindSafe`](core::panic::UnwindSafe) because it
/// owns an exclusive drain and a caller-provided replacement iterator. A
/// shared reference is [`RefUnwindSafe`](core::panic::RefUnwindSafe) when the
/// iterator, element, and allocator types provide that guarantee.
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
    drain: LocalDrain<'d, 'a, I::Item, A>,
    replace_with: I,
}

impl<I: Iterator, A: Allocator + Clone> fmt::Debug for LocalSplice<'_, '_, I, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).field("remaining", &self.drain.len()).finish()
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
        let (mut vec, insert_at) = unsafe { self.drain.close_tail() };
        // SAFETY: the source vector is live and uniquely borrowed through the
        // drain for the duration of this drop.
        let vec = unsafe { vec.as_mut() };

        // 3. Reserve the known lower bound and append the replacement after the
        //    tail. Normal arena growth may relocate the buffer, after which the
        //    guard rotates the contiguous tail-plus-replacement range. The guard
        //    also performs that rotation during unwind, so accepted replacements
        //    stay ordered when iteration or growth panics.
        let lower = self.replace_with.size_hint().0;
        let before = vec.len();
        let rotation = LocalSpliceRotationGuard { vec, insert_at, before };
        // #[gamma::skip(stmt.delete_call, reason = "The lower-bound reservation is only an optimization; pushes retain the same replacement elements and surface allocation failure later")]
        rotation.vec.reserve(lower);
        for item in self.replace_with.by_ref() {
            rotation.vec.push(item);
        }
    }
}

/// Rotates accepted splice replacements into place during normal or panicking exit.
struct LocalSpliceRotationGuard<'d, 'a, T, A: Allocator + Clone> {
    /// Source vector exclusively borrowed by the enclosing splice drain.
    vec: &'d mut LocalVec<'a, T, A>,
    /// Position where accepted replacements belong.
    insert_at: usize,
    /// Length immediately before replacement elements were appended.
    before: usize,
}

impl<T, A: Allocator + Clone> Drop for LocalSpliceRotationGuard<'_, '_, T, A> {
    fn drop(&mut self) {
        // `rotate_right(0)` is a no-op when no replacement was accepted.
        let added = self.vec.len() - self.before;
        self.vec.as_mut_slice()[self.insert_at..].rotate_right(added);
    }
}
