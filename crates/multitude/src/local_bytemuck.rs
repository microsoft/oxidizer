// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::empty_line_after_doc_comments,
    clippy::must_use_candidate,
    reason = "the local view mirrors the established BytemuckView API"
)]

//! Safe zero-initialized arena allocations for `bytemuck::Zeroable` types.
//!
//! # Usage
//!
//! Access is through the [`LocalBytemuckView`] obtained via [`LocalArena::bytemuck()`](crate::LocalArena::bytemuck):
//!
//! ```
//! # #[cfg(feature = "bytemuck")] {
//! use bytemuck::Zeroable;
//! use multitude::LocalArena;
//!
//! #[derive(Clone, Copy, Zeroable)]
//! #[repr(C)]
//! struct Pixel {
//!     r: u8,
//!     g: u8,
//!     b: u8,
//!     a: u8,
//! }
//!
//! let arena = LocalArena::new();
//! let pixel = arena.bytemuck().alloc_rc::<Pixel>();
//! assert_eq!(pixel.r, 0);
//! assert_eq!(pixel.a, 0);
//! # }
//! ```

use allocator_api2::alloc::{Allocator, Global};
use bytemuck::Zeroable;

use crate::AllocError;

/// Zero-cost view over an [`LocalArena`](crate::LocalArena) for safe zero-initialized allocation.
///
/// Exposes safe zero-initialized allocation methods for types implementing
/// the marker trait. Obtained via [`LocalArena`](crate::LocalArena)'s ecosystem-specific accessor.
///
/// ```
/// # #[cfg(feature = "bytemuck")]
/// # fn main() {
/// let arena = multitude::LocalArena::new();
/// let view: multitude::bytemuck::LocalBytemuckView<'_> = arena.bytemuck();
/// let value: multitude::Alloc<'_, u32> = view.alloc();
/// assert_eq!(*value, 0);
/// # }
/// # #[cfg(not(feature = "bytemuck"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct LocalBytemuckView<'a, A: Allocator + Clone = Global> {
    arena: &'a crate::LocalArena<A>,
}

impl<'a, A: Allocator + Clone> LocalBytemuckView<'a, A> {
    /// Construct a new view over the given arena.
    pub(crate) const fn new(arena: &'a crate::LocalArena<A>) -> Self {
        Self { arena }
    }

    /// Allocate a zero-initialized `T` and return an owning [`Alloc<T>`](crate::Alloc) into the arena.
    ///
    /// The returned handle's lifetime is tied to the arena.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.bytemuck().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of
    /// 32 KiB or greater.
    pub fn alloc<T: Zeroable>(&self) -> crate::Alloc<'a, T> {
        self.arena
            .try_alloc_with::<T, _>(T::zeroed)
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires
    /// alignment of 32 KiB or greater.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.bytemuck().try_alloc::<u32>()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc<T: Zeroable>(&self) -> Result<crate::Alloc<'a, T>, AllocError> {
        self.arena.try_alloc_with::<T, _>(T::zeroed)
    }

    /// Allocate a zero-initialized `T` slice in an owning [`Alloc`](crate::Alloc).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.bytemuck().alloc_slice(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 64 KiB or greater.
    pub fn alloc_slice<T: Zeroable>(&self, len: usize) -> crate::Alloc<'a, [T]> {
        self.arena
            .try_alloc_slice_fill_with(len, |_| T::zeroed())
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 64 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.bytemuck().try_alloc_slice(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice<T: Zeroable>(&self, len: usize) -> Result<crate::Alloc<'a, [T]>, AllocError> {
        self.arena.try_alloc_slice_fill_with(len, |_| T::zeroed())
    }

    /// Allocate a zero-initialized `T` and return a [`LocalBox<T, A>`](crate::LocalBox).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalBox<u32> = arena.bytemuck().alloc_box();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    pub fn alloc_box<T: Zeroable>(&self) -> crate::LocalBox<T, A> {
        self.arena
            .try_alloc_box_with::<T, _>(T::zeroed)
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalBox<u32> = arena.bytemuck().try_alloc_box()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_box<T: Zeroable>(&self) -> Result<crate::LocalBox<T, A>, AllocError> {
        self.arena.try_alloc_box_with::<T, _>(T::zeroed)
    }

    /// Allocate a zero-initialized `T` and return an [`LocalRc<T, A>`](crate::LocalRc).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.bytemuck().alloc_rc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).

    /// Fallible variant of [`Self::alloc_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.bytemuck().try_alloc_rc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```

    /// Allocate a zero-initialized slice of `T` and return an [`LocalRc<[T], A>`](crate::LocalRc).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.bytemuck().alloc_slice_rc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).

    /// Fallible variant of [`Self::alloc_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.bytemuck().try_alloc_slice_rc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```

    /// Allocate a zero-initialized `T` and return an [`LocalRc<T, A>`](crate::LocalRc).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.bytemuck().alloc_rc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    pub fn alloc_rc<T: Zeroable>(&self) -> crate::LocalRc<T, A> {
        self.arena
            .try_alloc_rc_with::<T, _>(T::zeroed)
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment greater or equal to 32 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let value: multitude::LocalRc<u32> = arena.bytemuck().try_alloc_rc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_rc<T: Zeroable>(&self) -> Result<crate::LocalRc<T, A>, AllocError> {
        self.arena.try_alloc_rc_with::<T, _>(T::zeroed)
    }

    /// Allocate a zero-initialized slice of `T` and return an [`LocalRc<[T], A>`](crate::LocalRc).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.bytemuck().alloc_slice_rc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    pub fn alloc_slice_rc<T: Zeroable>(&self, len: usize) -> crate::LocalRc<[T], A> {
        self.arena
            .try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::zeroed())
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment greater or equal to 32 KiB.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalRc<[u32]> = arena.bytemuck().try_alloc_slice_rc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice_rc<T: Zeroable>(&self, len: usize) -> Result<crate::LocalRc<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::zeroed())
    }

    /// Allocate a zero-initialized slice of `T` and return a [`LocalBox<[T], A>`](crate::LocalBox).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalBox<[u32]> = arena.bytemuck().alloc_slice_box(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    pub fn alloc_slice_box<T: Zeroable>(&self, len: usize) -> crate::LocalBox<[T], A> {
        self.arena
            .try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::LocalArena::new();
    /// let values: multitude::LocalBox<[u32]> = arena.bytemuck().try_alloc_slice_box(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    pub fn try_alloc_slice_box<T: Zeroable>(&self, len: usize) -> Result<crate::LocalBox<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
    }
}
