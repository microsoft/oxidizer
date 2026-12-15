// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(clippy::must_use_candidate, reason = "the local view mirrors the established ZerocopyView API")]

//! Safe zero-initialized arena allocations for `zerocopy::FromZeros` types.
//!
//! # Usage
//!
//! Access is through the [`LocalZerocopyView`] obtained via [`LocalArena::zerocopy()`](crate::LocalArena::zerocopy):
//!
//! ```
//! # #[cfg(feature = "zerocopy")] {
//! use multitude::LocalArena;
//! use zerocopy::FromZeros;
//!
//! #[derive(FromZeros)]
//! struct Header {
//!     version: u32,
//!     flags: u64,
//! }
//!
//! let arena = LocalArena::new();
//! let header = arena.zerocopy().alloc_rc::<Header>();
//! assert_eq!(header.version, 0);
//! assert_eq!(header.flags, 0);
//! # }
//! ```

use allocator_api2::alloc::{Allocator, Global};
use zerocopy::FromZeros;

use crate::{Alloc, AllocError, LocalArena, LocalBox, LocalRc};

/// Zero-cost view over an [`LocalArena`](crate::LocalArena) for safe zero-initialized allocation.
///
/// Exposes safe zero-initialized allocation methods for types implementing
/// the marker trait. Obtained via [`LocalArena`](crate::LocalArena)'s ecosystem-specific accessor.
///
/// ```
/// # #[cfg(feature = "zerocopy")]
/// # fn main() {
/// let arena = multitude::LocalArena::new();
/// let view: multitude::zerocopy::LocalZerocopyView<'_> = arena.zerocopy();
/// let value: multitude::Alloc<'_, u32> = view.alloc();
/// assert_eq!(*value, 0);
/// # }
/// # #[cfg(not(feature = "zerocopy"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct LocalZerocopyView<'a, A: Allocator + Clone = Global> {
    arena: &'a LocalArena<A>,
}

impl<'a, A: Allocator + Clone> LocalZerocopyView<'a, A> {
    /// Construct a new view over the given arena.
    pub(crate) const fn new(arena: &'a LocalArena<A>) -> Self {
        Self { arena }
    }

    /// Allocate a zero-initialized `T` and return an owning [`Alloc<T>`](crate::Alloc) into the arena.
    ///
    /// The returned handle's lifetime is tied to the arena.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.zerocopy().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of
    /// 32 KiB or greater.
    pub fn alloc<T: FromZeros>(&self) -> Alloc<'a, T> {
        self.arena
            .try_alloc_with::<T, _>(T::new_zeroed)
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires
    /// alignment of 32 KiB or greater.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.zerocopy().try_alloc::<u32>()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc<T: FromZeros>(&self) -> Result<Alloc<'a, T>, AllocError> {
        self.arena.try_alloc_with::<T, _>(T::new_zeroed)
    }

    /// Allocate a zero-initialized `T` slice in an owning [`Alloc`](crate::Alloc).
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.zerocopy().alloc_slice(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 64 KiB or greater.
    pub fn alloc_slice<T: FromZeros>(&self, len: usize) -> Alloc<'a, [T]> {
        self.arena
            .try_alloc_slice_fill_with(len, |_| T::new_zeroed())
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 64 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.zerocopy().try_alloc_slice(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice<T: FromZeros>(&self, len: usize) -> Result<Alloc<'a, [T]>, AllocError> {
        self.arena.try_alloc_slice_fill_with(len, |_| T::new_zeroed())
    }

    /// Allocates a zero-initialized value in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalBox<u32> = arena.zerocopy().alloc_box();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    pub fn alloc_box<T: FromZeros>(&self) -> LocalBox<T, A> {
        self.arena
            .try_alloc_box_with::<T, _>(T::new_zeroed)
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalBox<u32> = arena.zerocopy().try_alloc_box()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_box<T: FromZeros>(&self) -> Result<LocalBox<T, A>, AllocError> {
        self.arena.try_alloc_box_with::<T, _>(T::new_zeroed)
    }

    /// Allocates a zero-initialized value with shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.zerocopy().alloc_rc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    pub fn alloc_rc<T: FromZeros>(&self) -> LocalRc<T, A> {
        self.arena
            .try_alloc_rc_with::<T, _>(T::new_zeroed)
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment greater or equal to 32 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.zerocopy().try_alloc_rc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_rc<T: FromZeros>(&self) -> Result<LocalRc<T, A>, AllocError> {
        self.arena.try_alloc_rc_with::<T, _>(T::new_zeroed)
    }

    /// Allocates a zero-initialized slice with shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.zerocopy().alloc_slice_rc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    pub fn alloc_slice_rc<T: FromZeros>(&self, len: usize) -> LocalRc<[T], A> {
        self.arena
            .try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::new_zeroed())
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment greater or equal to 32 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.zerocopy().try_alloc_slice_rc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice_rc<T: FromZeros>(&self, len: usize) -> Result<LocalRc<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::new_zeroed())
    }

    /// Allocates a zero-initialized slice in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalBox<[u32]> = arena.zerocopy().alloc_slice_box(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails, the requested length produces an
    /// unrepresentable allocation layout, or `T` requires alignment of 32 KiB
    /// or greater.
    pub fn alloc_slice_box<T: FromZeros>(&self, len: usize) -> LocalBox<[T], A> {
        self.arena
            .try_alloc_slice_fill_with_box::<T, _>(len, |_| T::new_zeroed())
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails, the requested
    /// length produces an unrepresentable allocation layout, or `T` requires
    /// alignment of 32 KiB or greater.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalBox<[u32]> = arena.zerocopy().try_alloc_slice_box(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice_box<T: FromZeros>(&self, len: usize) -> Result<LocalBox<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::new_zeroed())
    }
}
