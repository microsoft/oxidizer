// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe zero-initialized arena allocations for `bytemuck::Zeroable` types.
//!
//! # Usage
//!
//! Access is through the [`BytemuckView`] obtained via [`Arena::bytemuck()`](crate::Arena::bytemuck):
//!
//! ```
//! # #[cfg(feature = "bytemuck")] {
//! use bytemuck::Zeroable;
//! use multitude::Arena;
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
//! let arena = Arena::new();
//! let pixel = arena.bytemuck().alloc_arc::<Pixel>();
//! assert_eq!(pixel.r, 0);
//! assert_eq!(pixel.a, 0);
//! # }
//! ```

use allocator_api2::alloc::{Allocator, Global};
use bytemuck::Zeroable;

#[cfg(any(test, feature = "bytemuck"))]
#[doc(inline)]
pub use crate::local_bytemuck::LocalBytemuckView;
use crate::{Alloc, AllocError, Arc, Arena, Box, Rc};

/// Zero-cost view over an [`Arena`] for safe zero-initialized allocation.
///
/// Exposes safe zero-initialized allocation methods for types implementing
/// the marker trait. Obtained via [`Arena`]'s ecosystem-specific accessor.
///
/// ```
/// # #[cfg(feature = "bytemuck")]
/// # fn main() {
/// let arena = multitude::Arena::new();
/// let view: multitude::bytemuck::BytemuckView<'_> = arena.bytemuck();
/// let value: multitude::Alloc<'_, u32> = view.alloc();
/// assert_eq!(*value, 0);
/// # }
/// # #[cfg(not(feature = "bytemuck"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct BytemuckView<'a, A: Allocator + Clone = Global> {
    arena: &'a Arena<A>,
}

impl<'a, A: Allocator + Clone> BytemuckView<'a, A> {
    /// Construct a new view over the given arena.
    #[inline]
    pub(crate) const fn new(arena: &'a Arena<A>) -> Self {
        Self { arena }
    }

    /// Allocates a zero-initialized value owned by the arena borrow.
    ///
    /// The returned handle's lifetime is tied to the arena.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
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
    #[must_use]
    #[inline]
    pub fn alloc<T: Zeroable>(&self) -> Alloc<'a, T> {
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.bytemuck().try_alloc::<u32>()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc<T: Zeroable>(&self) -> Result<Alloc<'a, T>, AllocError> {
        self.arena.try_alloc_with::<T, _>(T::zeroed)
    }

    /// Allocates a zero-initialized slice owned by the arena borrow.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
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
    #[must_use]
    #[inline]
    pub fn alloc_slice<T: Zeroable>(&self, len: usize) -> Alloc<'a, [T]> {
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
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.bytemuck().try_alloc_slice(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice<T: Zeroable>(&self, len: usize) -> Result<Alloc<'a, [T]>, AllocError> {
        self.arena.try_alloc_slice_fill_with(len, |_| T::zeroed())
    }

    /// Allocates a zero-initialized value in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Box<u32> = arena.bytemuck().alloc_box();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_box<T: Zeroable>(&self) -> Box<T, A> {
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Box<u32> = arena.bytemuck().try_alloc_box()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_box<T: Zeroable>(&self) -> Result<Box<T, A>, AllocError> {
        self.arena.try_alloc_box_with::<T, _>(T::zeroed)
    }

    /// Allocates a zero-initialized value with thread-safe shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Arc<u32> = arena.bytemuck().alloc_arc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_arc<T: Zeroable + Send + Sync>(&self) -> Arc<T, A>
    where
        A: Send + Sync,
    {
        self.arena
            .try_alloc_arc_with::<T, _>(T::zeroed)
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_arc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Arc<u32> = arena.bytemuck().try_alloc_arc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_arc<T: Zeroable + Send + Sync>(&self) -> Result<Arc<T, A>, AllocError>
    where
        A: Send + Sync,
    {
        self.arena.try_alloc_arc_with::<T, _>(T::zeroed)
    }

    /// Allocates a zero-initialized slice with thread-safe shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Arc<[u32]> = arena.bytemuck().alloc_slice_arc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_slice_arc<T: Zeroable + Send + Sync>(&self, len: usize) -> Arc<[T], A>
    where
        A: Send + Sync,
    {
        self.arena
            .try_alloc_slice_fill_with_arc::<T, _>(len, |_| T::zeroed())
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_arc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Arc<[u32]> = arena.bytemuck().try_alloc_slice_arc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_arc<T: Zeroable + Send + Sync>(&self, len: usize) -> Result<Arc<[T], A>, AllocError>
    where
        A: Send + Sync,
    {
        self.arena.try_alloc_slice_fill_with_arc::<T, _>(len, |_| T::zeroed())
    }

    /// Allocates a zero-initialized value with single-threaded shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Rc<u32> = arena.bytemuck().alloc_rc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    #[must_use]
    #[inline]
    pub fn alloc_rc<T: Zeroable>(&self) -> Rc<T, A> {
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Rc<u32> = arena.bytemuck().try_alloc_rc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_rc<T: Zeroable>(&self) -> Result<Rc<T, A>, AllocError> {
        self.arena.try_alloc_rc_with::<T, _>(T::zeroed)
    }

    /// Allocates a zero-initialized slice with single-threaded shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Rc<[u32]> = arena.bytemuck().alloc_slice_rc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    #[must_use]
    #[inline]
    pub fn alloc_slice_rc<T: Zeroable>(&self, len: usize) -> Rc<[T], A> {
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
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Rc<[u32]> = arena.bytemuck().try_alloc_slice_rc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_rc<T: Zeroable>(&self, len: usize) -> Result<Rc<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::zeroed())
    }

    /// Allocates a zero-initialized slice in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Box<[u32]> = arena.bytemuck().alloc_slice_box(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails, if `len` produces an
    /// unrepresentable allocation layout, or if `T` requires alignment of
    /// 32 KiB or greater.
    #[must_use]
    #[inline]
    pub fn alloc_slice_box<T: Zeroable>(&self, len: usize) -> Box<[T], A> {
        self.arena
            .try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
            .expect("bytemuck: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails, if `len`
    /// produces an unrepresentable allocation layout, or if `T` requires
    /// alignment of 32 KiB or greater.
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Box<[u32]> = arena.bytemuck().try_alloc_slice_box(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "bytemuck"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_box<T: Zeroable>(&self, len: usize) -> Result<Box<[T], A>, AllocError> {
        self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
    }
}

#[cfg(test)]
mod tests {
    //! Every `BytemuckView` entry point rejects a type aligned at or above
    //! the relevant cap. The smart-pointer paths and the single-value
    //! reference paths reject at the smart-pointer cap; the reference-slice
    //! paths reject only at the looser chunk cap.
    //!
    //! The tests run against [`capped_arena`], whose caps are lowered so the
    //! boundary is reachable by an alignment every codegen backend accepts.

    use crate::tests_support::{ChunkOverAligned, SmartPtrOverAligned, capped_arena};

    #[test]
    fn try_alloc_box_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc_box::<SmartPtrOverAligned>().unwrap_err();
    }

    #[test]
    fn try_alloc_arc_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc_arc::<SmartPtrOverAligned>().unwrap_err();
    }

    #[test]
    fn try_alloc_slice_box_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc_slice_box::<SmartPtrOverAligned>(4).unwrap_err();
    }

    #[test]
    fn try_alloc_slice_arc_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc_slice_arc::<SmartPtrOverAligned>(4).unwrap_err();
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_box_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc_box::<SmartPtrOverAligned>();
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_arc_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc_arc::<SmartPtrOverAligned>();
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_slice_box_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc_slice_box::<SmartPtrOverAligned>(4);
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_slice_arc_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc_slice_arc::<SmartPtrOverAligned>(4);
    }

    #[test]
    fn try_alloc_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc::<SmartPtrOverAligned>().unwrap_err();
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc::<SmartPtrOverAligned>();
    }

    #[test]
    fn try_alloc_slice_over_aligned_returns_err() {
        let arena = capped_arena();
        arena.bytemuck().try_alloc_slice::<ChunkOverAligned>(4).unwrap_err();
    }

    #[test]
    #[should_panic = "arena allocation failed"]
    fn alloc_slice_panics_on_over_aligned() {
        let arena = capped_arena();
        let _ = arena.bytemuck().alloc_slice::<ChunkOverAligned>(4);
    }
}
