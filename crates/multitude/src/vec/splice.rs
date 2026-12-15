// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`Vec::splice`] and its [`Splice`] iterator.

use core::any::type_name;
use core::fmt;
use core::iter::FusedIterator;
use core::ops::RangeBounds;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::vec::{Drain, Vec};

impl<'a, T, A: Allocator + Clone> Vec<'a, T, A> {
    /// Replace the elements in `range` with `replace_with`'s contents.
    ///
    /// Returns an iterator over the removed elements. Mirrors
    /// [`std::vec::Vec::splice`], including its **lazy** semantics: the removal
    /// is finalized and the replacement inserted when the returned [`Splice`]
    /// is dropped. `replace_with` is converted to an iterator immediately, but
    /// its elements are pulled only while the adapter is dropped. The work is
    /// done in the vector's own arena storage with no temporary heap
    /// allocation.
    ///
    /// If iteration or allocation panics, elements already accepted from the
    /// replacement remain inserted; the operation does not roll them back.
    ///
    /// Forgetting the adapter skips replacement iteration and splice cleanup
    /// and leaves the replacement iterator and its remaining values
    /// unconsumed. The removed range then follows [`Vec::drain`].
    ///
    /// # Panics
    ///
    /// Panics if the start of the range is greater than the end, or if the end
    /// is greater than `len`.
    ///
    /// Because the replacement is inserted lazily when the returned [`Splice`]
    /// is dropped, that drop also panics if the backing allocator fails while
    /// growing the vector to hold the replacement elements.
    /// ```
    /// use multitude::Arena;
    ///
    /// let arena = Arena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2, 3]);
    /// let removed: std::vec::Vec<_> = values.splice(1..2, [4, 5]).collect();
    /// assert_eq!(removed, [2]);
    /// assert_eq!(values.as_slice(), &[1, 4, 5, 3]);
    /// ```
    pub fn splice<R, I>(&mut self, range: R, replace_with: I) -> Splice<'_, 'a, I::IntoIter, A>
    where
        R: RangeBounds<usize>,
        I: IntoIterator<Item = T>,
    {
        Splice {
            drain: self.drain(range),
            replace_with: replace_with.into_iter(),
        }
    }
}

/// Iterator over the elements removed by [`Vec::splice`].
///
/// Yields the removed elements (double-ended). The replacement is inserted
/// when this iterator is dropped.
///
/// This adapter is not [`UnwindSafe`](core::panic::UnwindSafe) because it
/// owns an exclusive drain and a caller-provided replacement iterator. A
/// shared reference is [`RefUnwindSafe`](core::panic::RefUnwindSafe) when the
/// iterator, element, and allocator types provide that guarantee.
/// ```
/// use multitude::Arena;
/// use multitude::vec::Splice;
///
/// let arena = Arena::new();
/// let mut values = arena.alloc_vec();
/// values.extend_from_slice([1, 2]);
/// let mut splice: Splice<'_, '_, _, _> = values.splice(..1, [3]);
/// assert_eq!(splice.next(), Some(1));
/// ```
pub struct Splice<'d, 'a, I: Iterator, A: Allocator + Clone> {
    drain: Drain<'d, 'a, I::Item, A>,
    replace_with: I,
}

impl<I: Iterator, A: Allocator + Clone> fmt::Debug for Splice<'_, '_, I, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).field("remaining", &self.drain.len()).finish()
    }
}

impl<I: Iterator, A: Allocator + Clone> Iterator for Splice<'_, '_, I, A> {
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<I::Item> {
        self.drain.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.drain.size_hint()
    }
}

impl<I: Iterator, A: Allocator + Clone> DoubleEndedIterator for Splice<'_, '_, I, A> {
    #[inline]
    fn next_back(&mut self) -> Option<I::Item> {
        self.drain.next_back()
    }
}

impl<I: Iterator, A: Allocator + Clone> ExactSizeIterator for Splice<'_, '_, I, A> {}
impl<I: Iterator, A: Allocator + Clone> FusedIterator for Splice<'_, '_, I, A> {}

impl<I: Iterator, A: Allocator + Clone> Drop for Splice<'_, '_, I, A> {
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

        // 3. Reserve the known lower bound, append the replacement after the
        //    tail, and rotate it in front of the tail. The guard performs the
        //    rotation during unwind, so accepted replacements stay ordered
        //    when iteration or growth panics.
        let before = vec.len();
        let lower = self.replace_with.size_hint().0;
        vec.reserve(lower);
        let _rotation = SpliceRotationGuard {
            vec: NonNull::from(&mut *vec),
            insert_at,
            before,
        };
        for item in self.replace_with.by_ref() {
            vec.push(item);
        }
    }
}

/// Rotates accepted splice replacements into place during normal or panicking exit.
struct SpliceRotationGuard<'a, T, A: Allocator + Clone> {
    /// Unique source vector pointer retained by the enclosing splice drain.
    vec: NonNull<Vec<'a, T, A>>,
    /// Position where accepted replacements belong.
    insert_at: usize,
    /// Length immediately before replacement elements were appended.
    before: usize,
}

impl<T, A: Allocator + Clone> Drop for SpliceRotationGuard<'_, T, A> {
    fn drop(&mut self) {
        // SAFETY: the enclosing `Splice` exclusively borrows the vector and
        // does not yield the borrow elsewhere before this guard drops. The
        // vector remains live and contains an initialized prefix through its
        // current length.
        let vec = unsafe { self.vec.as_mut() };
        // `rotate_right(0)` is a no-op when no replacement was accepted.
        let added = vec.len() - self.before;
        vec.as_mut_slice()[self.insert_at..].rotate_right(added);
    }
}
