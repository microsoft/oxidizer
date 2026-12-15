// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Owning iterator returned by [`LocalVec::into_iter`].

use core::any::type_name;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::{fmt, iter};

use allocator_api2::alloc::Allocator;

use crate::LocalArena;
use crate::internal::arena_buf::DrainAll;
use crate::vec::LocalVec;

/// Owning iterator over the elements of an arena-backed [`LocalVec`].
///
/// The iterator extracts the underlying buffer from the consumed `LocalVec`,
/// then yields ownership of each element via an internal drain. Dropping the
/// iterator drops any elements that it has not yielded. Backing storage follows
/// the arena's normal reset and teardown lifecycle.
///
/// By-value ownership is not [`UnwindSafe`](core::panic::UnwindSafe) because
/// the internal drain carries an exclusive-borrow marker. Shared references
/// are [`RefUnwindSafe`](core::panic::RefUnwindSafe) when the element and
/// allocator types provide that guarantee.
/// ```
/// use multitude::LocalArena;
/// use multitude::vec::LocalIntoIter;
///
/// let arena = LocalArena::new();
/// let mut values = arena.alloc_vec();
/// values.extend_from_slice([1, 2]);
/// let iter: LocalIntoIter<'_, i32, _> = values.into_iter();
/// assert_eq!(iter.collect::<std::vec::Vec<_>>(), [1, 2]);
/// ```
pub struct LocalIntoIter<'a, T, A: Allocator + Clone> {
    inner: DrainAll<'a, T>,
    // Hold the arena reference so the iterator's lifetime is tied to it.
    _arena: PhantomData<&'a LocalArena<A>>,
}

impl<'a, T, A: Allocator + Clone> LocalIntoIter<'a, T, A> {
    /// Consume `vec` to construct the owning iterator.
    pub(super) fn new(vec: LocalVec<'a, T, A>) -> Self {
        let mut vec = ManuallyDrop::new(vec);
        let inner = vec.buf.drain_all();
        Self {
            inner,
            _arena: PhantomData,
        }
    }
}

impl<T, A: Allocator + Clone> Iterator for LocalIntoIter<'_, T, A> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.inner.next()
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<T, A: Allocator + Clone> DoubleEndedIterator for LocalIntoIter<'_, T, A> {
    fn next_back(&mut self) -> Option<T> {
        self.inner.next_back()
    }
}

impl<T, A: Allocator + Clone> ExactSizeIterator for LocalIntoIter<'_, T, A> {}
impl<T, A: Allocator + Clone> iter::FusedIterator for LocalIntoIter<'_, T, A> {}

impl<T: fmt::Debug, A: Allocator + Clone> fmt::Debug for LocalIntoIter<'_, T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("remaining", &self.inner.size_hint().0)
            .finish()
    }
}
