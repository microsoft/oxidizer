// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Standard trait impls for [`LocalVec`].

use core::borrow::{Borrow, BorrowMut};
use core::cmp::Ordering;
use core::hash::{Hash, Hasher};
use core::ops::{Deref, DerefMut};
use core::{fmt, slice};

use allocator_api2::alloc::Allocator;

use crate::LocalArena;
use crate::vec::{LocalFromIteratorIn, LocalIntoIter, LocalVec};

impl<T, A: Allocator + Clone> Deref for LocalVec<'_, T, A> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator + Clone> DerefMut for LocalVec<'_, T, A> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Allocator + Clone> AsRef<[T]> for LocalVec<'_, T, A> {
    fn as_ref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator + Clone> AsMut<[T]> for LocalVec<'_, T, A> {
    fn as_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Allocator + Clone> Borrow<[T]> for LocalVec<'_, T, A> {
    fn borrow(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T, A: Allocator + Clone> BorrowMut<[T]> for LocalVec<'_, T, A> {
    fn borrow_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<T, A: Allocator + Clone> Extend<T> for LocalVec<'_, T, A> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        // #[gamma::skip(stmt.delete_call, reason = "The lower-bound reservation is only an optimization; incremental pushes preserve the resulting vector and allocation behavior")]
        self.reserve(lower);
        for item in iter {
            self.push(item);
        }
    }
}

impl<'a, 'b, T: Copy + 'b, A: Allocator + Clone> Extend<&'b T> for LocalVec<'a, T, A>
where
    'a: 'b,
{
    fn extend<I: IntoIterator<Item = &'b T>>(&mut self, iter: I) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        // #[gamma::skip(stmt.delete_call, reason = "The lower-bound reservation is only an optimization; incremental pushes preserve the resulting vector and allocation behavior")]
        self.reserve(lower);
        for item in iter {
            self.push(*item);
        }
    }
}

impl<T: fmt::Debug, A: Allocator + Clone> fmt::Debug for LocalVec<'_, T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

// `PartialEq` mirrors `std::vec::Vec`'s comparison matrix: slices compare in
// either direction, arrays and array references are right operands, and Cow is
// a left operand.
impl<'b, T: PartialEq<U>, U, A: Allocator + Clone, A2: Allocator + Clone> PartialEq<LocalVec<'b, U, A2>> for LocalVec<'_, T, A> {
    fn eq(&self, other: &LocalVec<'b, U, A2>) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<[U]> for LocalVec<'_, T, A> {
    fn eq(&self, other: &[U]) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<LocalVec<'_, U, A>> for [T] {
    fn eq(&self, other: &LocalVec<'_, U, A>) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<&[U]> for LocalVec<'_, T, A> {
    fn eq(&self, other: &&[U]) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<LocalVec<'_, U, A>> for &[T] {
    fn eq(&self, other: &LocalVec<'_, U, A>) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<&mut [U]> for LocalVec<'_, T, A> {
    fn eq(&self, other: &&mut [U]) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone> PartialEq<LocalVec<'_, U, A>> for &mut [T] {
    fn eq(&self, other: &LocalVec<'_, U, A>) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone, const N: usize> PartialEq<[U; N]> for LocalVec<'_, T, A> {
    fn eq(&self, other: &[U; N]) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U>, U, A: Allocator + Clone, const N: usize> PartialEq<&[U; N]> for LocalVec<'_, T, A> {
    fn eq(&self, other: &&[U; N]) -> bool {
        self[..] == other[..]
    }
}
impl<T: PartialEq<U> + Clone, U, A: Allocator + Clone> PartialEq<LocalVec<'_, U, A>> for alloc::borrow::Cow<'_, [T]> {
    fn eq(&self, other: &LocalVec<'_, U, A>) -> bool {
        self[..] == other[..]
    }
}
impl<T: Eq, A: Allocator + Clone> Eq for LocalVec<'_, T, A> {}
impl<T: PartialOrd, A: Allocator + Clone> PartialOrd for LocalVec<'_, T, A> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.as_slice().partial_cmp(other.as_slice())
    }
}
impl<T: Ord, A: Allocator + Clone> Ord for LocalVec<'_, T, A> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_slice().cmp(other.as_slice())
    }
}
impl<T: Hash, A: Allocator + Clone> Hash for LocalVec<'_, T, A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T: Clone, A: Allocator + Clone> Clone for LocalVec<'_, T, A> {
    fn clone(&self) -> Self {
        let mut out = LocalVec::with_capacity_in(self.len(), self.arena);
        for item in self.as_slice() {
            out.push(item.clone());
        }
        out
    }
}

impl<'a, T, A: Allocator + Clone> IntoIterator for LocalVec<'a, T, A> {
    type Item = T;
    type IntoIter = LocalIntoIter<'a, T, A>;
    fn into_iter(self) -> Self::IntoIter {
        LocalIntoIter::new(self)
    }
}

impl<'a, T, A: Allocator + Clone> LocalFromIteratorIn<'a, T, A> for LocalVec<'a, T, A> {
    fn from_iter_in<I: IntoIterator<Item = T>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        Self::from_iter_in(iter, arena)
    }
}

impl<'b, T, A: Allocator + Clone> IntoIterator for &'b LocalVec<'_, T, A> {
    type Item = &'b T;
    type IntoIter = slice::Iter<'b, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'b, T, A: Allocator + Clone> IntoIterator for &'b mut LocalVec<'_, T, A> {
    type Item = &'b mut T;
    type IntoIter = slice::IterMut<'b, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
impl<T: serde::ser::Serialize, A: Allocator + Clone> serde::ser::Serialize for LocalVec<'_, T, A> {
    fn serialize<S: serde::ser::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

#[cfg(any(test, feature = "std"))]
use std::io;

#[cfg(any(test, feature = "std"))]
impl<A: Allocator + Clone> io::Write for LocalVec<'_, u8, A> {
    /// Appends all of `buf` and returns its length on successful return.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.extend_from_slice(buf);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<I: slice::SliceIndex<[T]>, T, A: Allocator + Clone> core::ops::Index<I> for LocalVec<'_, T, A> {
    type Output = I::Output;
    fn index(&self, index: I) -> &Self::Output {
        core::ops::Index::index(&**self, index)
    }
}

impl<I: slice::SliceIndex<[T]>, T, A: Allocator + Clone> core::ops::IndexMut<I> for LocalVec<'_, T, A> {
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        core::ops::IndexMut::index_mut(&mut **self, index)
    }
}

impl<T, A: Allocator + Clone> AsRef<Self> for LocalVec<'_, T, A> {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl<T, A: Allocator + Clone> AsMut<Self> for LocalVec<'_, T, A> {
    fn as_mut(&mut self) -> &mut Self {
        self
    }
}

impl<'a, T, A: Allocator + Clone, const N: usize> TryFrom<LocalVec<'a, T, A>> for [T; N] {
    type Error = LocalVec<'a, T, A>;

    /// Converts an equal-length `LocalVec` into an array.
    ///
    /// A length mismatch returns the original `LocalVec` unchanged. This
    /// mirrors `std`'s `TryFrom<Vec<T>> for [T; N]`.
    fn try_from(mut v: LocalVec<'a, T, A>) -> Result<Self, Self::Error> {
        if v.len() != N {
            return Err(v);
        }
        // SAFETY: `v` has exactly `N` initialized elements. Read them out as
        // an array, then set the length to 0 so the `LocalVec`'s `Drop` does not
        // re-drop the moved-out elements. The arena may or may not reclaim the
        // empty buffer's storage.
        unsafe {
            let arr = core::ptr::read(v.as_ptr().cast::<[T; N]>());
            v.set_len(0);
            Ok(arr)
        }
    }
}
