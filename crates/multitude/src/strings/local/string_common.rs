// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared builder-shell boilerplate for arena-backed `LocalString` (UTF-8) and
//! `LocalUtf16String` (UTF-16). Both types are thin wrappers around
//! `crate::vec::LocalVec<'a, $Elem, A>` with identical lifecycle / capacity /
//! pointer-access surface. Validation, push/insert/remove, freeze, and
//! formatting are encoding-specific and stay hand-written in the per-type
//! modules.
//!
//! Element type (`u8` for UTF-8, `u16` for UTF-16) is threaded through the
//! macro because `as_ptr`/`as_mut_ptr` types differ.

use core::ops::{Bound, Range, RangeBounds};

/// Normalizes public range spellings and validates their numeric bounds.
#[expect(
    clippy::panic,
    reason = "invalid caller range bounds violate the collection operation's API contract"
)]
pub(in crate::strings) fn normalize_range<R: RangeBounds<usize>>(range: R, len: usize, operation: &str) -> Range<usize> {
    let start = match range.start_bound() {
        Bound::Included(&i) => i,
        Bound::Excluded(&i) => i
            .checked_add(1)
            .unwrap_or_else(|| panic!("{operation}: start bound overflows usize")),
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&i) => i.checked_add(1).unwrap_or_else(|| panic!("{operation}: end bound overflows usize")),
        Bound::Excluded(&i) => i,
        Bound::Unbounded => len,
    };
    assert!(start <= end, "{operation}: start > end");
    assert!(end <= len, "{operation}: end > len");
    start..end
}

macro_rules! impl_arena_string_common {
    ($Ty:ident, $Elem:ty, $units:literal) => {
        impl<'a, A: allocator_api2::alloc::Allocator + Clone> $Ty<'a, A> {
            /// Create a new, empty arena-backed string.
            ///
            /// No allocation is performed until the first push.
            pub(crate) const fn new_in(arena: &'a $crate::LocalArena<A>) -> Self {
                Self {
                    inner: $crate::vec::LocalVec::new_in(arena),
                }
            }

            #[doc = concat!("Create an arena-backed string with capacity for `cap` ", $units, ".")]
            ///
            /// # Panics
            ///
            /// Panics if the backing allocator fails. Use
            /// [`Self::try_with_capacity_in`] for a fallible variant.
            pub(crate) fn with_capacity_in(cap: usize, arena: &'a $crate::LocalArena<A>) -> Self {
                Self {
                    inner: $crate::vec::LocalVec::with_capacity_in(cap, arena),
                }
            }

            /// Fallible variant of [`Self::with_capacity_in`].
            ///
            /// # Errors
            ///
            /// Returns [`$crate::AllocError`] if the backing allocator fails,
            /// or if computing the required capacity overflows `usize`. Use
            /// [`$crate::AllocError::is_allocator_failure`] and
            /// [`$crate::AllocError::is_capacity_overflow`] to tell the two apart.
            pub(crate) fn try_with_capacity_in(cap: usize, arena: &'a $crate::LocalArena<A>) -> Result<Self, $crate::AllocError> {
                Ok(Self {
                    inner: $crate::vec::LocalVec::try_with_capacity_in(cap, arena)?,
                })
            }

            #[doc = concat!("Returns the length of this string in ", $units, ".")]
            pub const fn len(&self) -> usize {
                self.inner.len()
            }

            /// Returns `true` if this string has a length of zero.
            ///
            /// An empty string can retain capacity reserved by earlier writes.
            pub const fn is_empty(&self) -> bool {
                self.inner.is_empty()
            }

            #[doc = concat!("Returns this string's capacity, in ", $units, ".")]
            pub const fn capacity(&self) -> usize {
                self.inner.capacity()
            }

            #[doc = concat!("Reserve capacity for at least `additional` more ", $units, ".")]
            ///
            /// # Panics
            ///
            /// Panics if the backing allocator fails. Use
            /// [`Self::try_reserve`] for a fallible variant.
            pub fn reserve(&mut self, additional: usize) {
                self.inner.reserve(additional);
            }

            /// Fallible variant of [`Self::reserve`].
            ///
            /// # Errors
            ///
            /// Returns [`$crate::AllocError`] if the backing allocator fails,
            /// or if `len + additional` overflows `usize`. Use
            /// [`$crate::AllocError::is_allocator_failure`] and
            /// [`$crate::AllocError::is_capacity_overflow`] to tell the two apart.
            pub fn try_reserve(&mut self, additional: usize) -> Result<(), $crate::AllocError> {
                self.inner.try_reserve(additional)
            }

            #[doc = concat!("Ensure capacity for `len + additional` ", $units, ".")]
            ///
            /// This does not shrink existing capacity. On growth, it avoids the
            /// amortized-growth slack of [`Self::reserve`].
            pub fn reserve_exact(&mut self, additional: usize) {
                self.inner.reserve_exact(additional);
            }

            /// Fallible variant of [`Self::reserve_exact`].
            ///
            /// # Errors
            ///
            /// Returns [`$crate::AllocError`] if the backing allocator fails,
            /// or if `len + additional` overflows `usize`. Use
            /// [`$crate::AllocError::is_allocator_failure`] and
            /// [`$crate::AllocError::is_capacity_overflow`] to tell the two apart.
            pub fn try_reserve_exact(&mut self, additional: usize) -> Result<(), $crate::AllocError> {
                self.inner.try_reserve_exact(additional)
            }

            /// Release any unused capacity back to the chunk's bump cursor.
            ///
            /// O(1) when the backing buffer is at the chunk's bump cursor;
            /// otherwise a no-op. See [`crate::vec::LocalVec::shrink_to_fit`].
            pub fn shrink_to_fit(&mut self) {
                self.inner.shrink_to_fit();
            }

            #[doc = concat!("Shrink the capacity with a lower bound in ", $units, ".")]
            ///
            /// See [`crate::vec::LocalVec::shrink_to`].
            pub fn shrink_to(&mut self, min_capacity: usize) {
                self.inner.shrink_to(min_capacity);
            }

            /// Truncates this string, removing all contents.
            ///
            /// The capacity is preserved.
            pub fn clear(&mut self) {
                self.inner.clear();
            }
        }

        impl<A: allocator_api2::alloc::Allocator + Clone> Eq for $Ty<'_, A> {}

        impl<A: allocator_api2::alloc::Allocator + Clone> PartialOrd for $Ty<'_, A> {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(Ord::cmp(self, other))
            }
        }
    };
}

pub(in crate::strings) use impl_arena_string_common;
