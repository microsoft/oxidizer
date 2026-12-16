// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Basic inherent methods.

use core::mem::MaybeUninit;

use allocator_api2::alloc::Allocator;

use crate::arena::ExpectAlloc;
use crate::vec::LocalVec;
use crate::vec::capacity::{extend_needs_growth, grow_target};
use crate::{AllocError, LocalArena};

impl<'a, T, A: Allocator + Clone> LocalVec<'a, T, A> {
    /// Create an empty vector backed by `arena`. No allocation until the first push.
    #[inline]
    pub(crate) const fn new_in(arena: &'a LocalArena<A>) -> Self {
        Self::from_empty(arena)
    }

    /// Create an empty vector with capacity for at least `cap` elements.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    /// Use [`Self::try_with_capacity_in`] for a fallible variant.
    pub(crate) fn with_capacity_in(cap: usize, arena: &'a LocalArena<A>) -> Self {
        (Self::try_with_capacity_in(cap, arena)).expect_alloc()
    }

    /// Fallible variant of [`Self::with_capacity_in`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data
    /// alignment is at least 32 KiB.
    pub(crate) fn try_with_capacity_in(cap: usize, arena: &'a LocalArena<A>) -> Result<Self, AllocError> {
        let mut v = Self::new_in(arena);
        if cap > 0 {
            v.try_grow_to(cap)?;
        }
        Ok(v)
    }

    /// Push a value.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_push`] for a fallible variant.
    #[expect(
        clippy::inline_always,
        reason = "hot path; force-inlining keeps the capacity check and write tight in callers' loops"
    )]
    #[inline(always)]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.push(7);
    /// assert_eq!(values.as_slice(), &[7]);
    /// ```
    pub fn push(&mut self, value: T) {
        if let Err(value) = self.buf.push_within_cap(value) {
            if let Err(error) = self.try_grow_one() {
                panic_alloc_error(error);
            }
            self.buf.push_within_cap(value).ok().expect("capacity grown above to fit one push");
        }
    }

    /// Fallible variant of [`Self::push`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "hot path; mirror of `push` keeps the capacity check and write tight in callers' loops"
    )]
    #[expect(
        clippy::missing_panics_doc,
        reason = "the internal `.expect` is guarded by the capacity growth immediately above"
    )]
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.try_push(7)?;
    /// assert_eq!(values.as_slice(), &[7]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_push(&mut self, value: T) -> Result<(), AllocError> {
        if let Err(value) = self.buf.push_within_cap(value) {
            self.try_grow_one()?;
            self.buf.push_within_cap(value).ok().expect("capacity grown above to fit one push");
        }
        Ok(())
    }

    /// Pop a value.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.push(7);
    /// assert_eq!(values.pop(), Some(7));
    /// assert_eq!(values.pop(), None);
    /// ```
    pub fn pop(&mut self) -> Option<T> {
        self.buf.pop()
    }

    /// Reserve capacity for at least `additional` more elements.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails, the data alignment is at least
    /// 32 KiB, or `len + additional` exceeds the addressable capacity.
    #[inline]
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec::<u8>();
    /// values.reserve(8);
    /// assert!(values.capacity() >= 8);
    /// ```
    pub fn reserve(&mut self, additional: usize) {
        if let Err(error) = self.try_reserve(additional) {
            panic_alloc_error(error);
        }
    }

    /// Fallible variant of [`Self::reserve`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails, the data
    /// alignment is at least 32 KiB, or `len + additional` exceeds the
    /// addressable capacity. Use
    /// [`AllocError::is_capacity_overflow`] to distinguish that last case.
    #[inline]
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec::<u8>();
    /// values.try_reserve(8)?;
    /// assert!(values.capacity() >= 8);
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), AllocError> {
        let needed = self.buf.len().checked_add(additional).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        if needed <= self.buf.cap() {
            return Ok(());
        }
        self.try_grow_to(grow_target(self.buf.cap(), needed))
    }

    /// Drop all elements but keep the capacity.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2]);
    /// values.clear();
    /// assert!(values.is_empty());
    /// ```
    pub fn clear(&mut self) {
        self.buf.clear();
    }

    /// Returns the number of elements in the vector.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.push(1);
    /// assert_eq!(values.len(), 1);
    /// ```
    pub const fn len(&self) -> usize {
        self.buf.len()
    }

    /// Returns `true` if the vector contains no elements.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// assert!(values.is_empty());
    /// values.push(1);
    /// assert!(!values.is_empty());
    /// ```
    pub const fn is_empty(&self) -> bool {
        self.buf.len() == 0
    }

    /// Returns the total number of elements the vector can hold without reallocating.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let values = arena.alloc_vec_with_capacity::<u8>(8);
    /// assert!(values.capacity() >= 8);
    /// ```
    pub const fn capacity(&self) -> usize {
        self.buf.cap()
    }

    /// Returns a slice view of the vector's contents.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2]);
    /// assert_eq!(values.as_slice(), &[1, 2]);
    /// ```
    pub fn as_slice(&self) -> &[T] {
        self.buf.as_slice()
    }

    /// Returns a mutable slice view of the vector's contents.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2]);
    /// values.as_mut_slice().reverse();
    /// assert_eq!(values.as_slice(), &[2, 1]);
    /// ```
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.buf.as_mut_slice()
    }

    /// Appends all elements of `other` to this vector by copying them.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.extend_from_slice([1, 2, 3]);
    /// assert_eq!(values.as_slice(), &[1, 2, 3]);
    /// ```
    pub fn extend_from_slice(&mut self, other: impl AsRef<[T]>)
    where
        T: Copy,
    {
        let other = other.as_ref();
        // #[gamma::skip(cond.always_true, reason = "When the slice already fits, the slow helper's try_reserve returns immediately without allocation, mutation, or error")]
        if extend_needs_growth(self.buf.remaining_cap(), other.len()) {
            self.extend_from_slice_slow(other.len());
        }
        self.buf.extend_copy(other);
    }

    /// Fallible variant of [`Self::extend_from_slice`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data
    /// alignment is at least 32 KiB.
    /// ```
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.try_extend_from_slice([1, 2, 3])?;
    /// assert_eq!(values.as_slice(), &[1, 2, 3]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn try_extend_from_slice(&mut self, other: impl AsRef<[T]>) -> Result<(), AllocError>
    where
        T: Copy,
    {
        let other = other.as_ref();
        let cap = self.buf.cap();
        let len = self.buf.len();
        // `len <= cap` is a LocalVec invariant, so this subtraction never underflows
        // and avoids the `checked_add` overflow guard on the hot fast path.
        if cap - len < other.len() {
            // #[gamma::skip(try.propagate_to_unwrap, reason = "A valid Rust slice has at most isize::MAX elements and the vector invariant limits len the same way, so this sum cannot overflow for a conforming slice")]
            let needed = len.checked_add(other.len()).ok_or(AllocError::CAPACITY_OVERFLOW)?;
            self.try_grow_to(grow_target(cap, needed))?;
        }
        self.buf.extend_copy(other);
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn extend_from_slice_slow(&mut self, additional: usize) {
        if let Err(error) = self.try_reserve(additional) {
            panic_alloc_error(error);
        }
    }

    /// Build a `LocalVec` by collecting `iter` into a fresh vector backed by `arena`.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails on growth.
    /// ```
    /// use multitude::LocalArena;
    /// use multitude::vec::LocalVec;
    ///
    /// let arena = LocalArena::new();
    /// let values = LocalVec::from_iter_in(1..=3, &arena);
    /// assert_eq!(values.as_slice(), &[1, 2, 3]);
    /// ```
    pub fn from_iter_in<I: IntoIterator<Item = T>>(iter: I, arena: &'a LocalArena<A>) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut v = Self::with_capacity_in(lower, arena);
        for item in iter {
            v.push(item);
        }
        v
    }

    /// Returns a raw pointer to the vector's current element buffer.
    ///
    /// Acquiring the pointer is safe. A later operation that grows or moves the
    /// vector can invalidate it as a pointer to the current elements.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.push(9);
    /// let pointer = values.as_ptr();
    /// // SAFETY: `push` initialized the first element and no operation moved
    /// // the buffer before this read.
    /// assert_eq!(unsafe { pointer.read() }, 9);
    /// ```
    pub const fn as_ptr(&self) -> *const T {
        self.buf.as_ptr()
    }

    /// Returns a mutable raw pointer to the vector's current element buffer.
    ///
    /// Acquiring the pointer is safe; dereferencing it is not. A later operation
    /// that grows or moves the vector can invalidate it as a pointer to the
    /// current elements.
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec();
    /// values.push(1);
    /// let pointer = values.as_mut_ptr();
    /// // SAFETY: the pointer addresses the initialized first element.
    /// unsafe { pointer.write(2) };
    /// assert_eq!(values.as_slice(), &[2]);
    /// ```
    pub const fn as_mut_ptr(&mut self) -> *mut T {
        self.buf.as_mut_ptr()
    }

    /// Return the vector's spare capacity as `MaybeUninit<T>` elements.
    ///
    /// This mirrors [`std::vec::Vec::spare_capacity_mut`].
    /// ```
    /// use multitude::LocalArena;
    ///
    /// let arena = LocalArena::new();
    /// let mut values = arena.alloc_vec_with_capacity::<u8>(1);
    /// values.spare_capacity_mut()[0].write(5);
    /// // SAFETY: the first spare slot was initialized above.
    /// unsafe { values.set_len(1) };
    /// assert_eq!(values.as_slice(), &[5]);
    /// ```
    pub fn spare_capacity_mut(&mut self) -> &mut [MaybeUninit<T>] {
        self.buf.spare_capacity_mut()
    }
}

impl<T, A: Allocator + Clone> LocalVec<'_, T, A> {
    /// Grow capacity by at least 1 using the amortized doubling policy.
    #[cold]
    #[inline(never)]
    fn try_grow_one(&mut self) -> Result<(), AllocError> {
        let cur = self.buf.cap();
        // #[gamma::skip(literal.int_increment, reason = "min-four doubled growth covers both cur plus one and cur plus two; either overflow path returns CAPACITY_OVERFLOW")]
        // #[gamma::skip(try.propagate_to_unwrap, literal.int_decrement, reason = "This helper runs only when the buffer is full; a ZST has usize::MAX capacity and never enters it, while a smaller capacity can add one safely and zero still reaches the same required-capacity growth policy")]
        let target = grow_target(cur, cur.checked_add(1).ok_or(AllocError::CAPACITY_OVERFLOW)?);
        self.try_grow_to(target)
    }
}

/// Panics through the infallible vector API while preserving the allocation cause.
#[cold]
#[inline(never)]
#[track_caller]
#[expect(clippy::panic, reason = "documented panic path of the infallible vector API")]
fn panic_alloc_error(error: AllocError) -> ! {
    panic!("multitude: local vector allocation failed: {error}")
}
