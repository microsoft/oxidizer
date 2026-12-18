// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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

use crate::internal::constants::CHUNK_ALIGN;
use crate::{Alloc, AllocError, LocalArena, LocalBox, LocalRc};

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
    arena: &'a LocalArena<A>,
}

impl<'a, A: Allocator + Clone> LocalBytemuckView<'a, A> {
    /// Construct a new view over the given arena.
    pub(crate) const fn new(arena: &'a LocalArena<A>) -> Self {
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
    #[must_use]
    pub fn alloc<T: Zeroable>(&self) -> Alloc<'a, T> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_with::<T, _>(T::zeroed))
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
    pub fn try_alloc<T: Zeroable>(&self) -> Result<Alloc<'a, T>, AllocError> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_with::<T, _>(T::zeroed))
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
    #[must_use]
    pub fn alloc_slice<T: Zeroable>(&self, len: usize) -> Alloc<'a, [T]> {
        LocalArena::<A>::try_chunk_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_slice_fill_with(len, |_| T::zeroed()))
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
    pub fn try_alloc_slice<T: Zeroable>(&self, len: usize) -> Result<Alloc<'a, [T]>, AllocError> {
        LocalArena::<A>::try_chunk_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_slice_fill_with(len, |_| T::zeroed()))
    }

    /// Allocates a zero-initialized value in a detached box.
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
    #[must_use]
    pub fn alloc_box<T: Zeroable>(&self) -> LocalBox<T, A> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_box_with::<T, _>(T::zeroed))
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
    pub fn try_alloc_box<T: Zeroable>(&self) -> Result<LocalBox<T, A>, AllocError> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_box_with::<T, _>(T::zeroed))
    }

    /// Allocates a zero-initialized value with shared ownership.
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
    #[must_use]
    pub fn alloc_rc<T: Zeroable>(&self) -> LocalRc<T, A> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_rc_with::<T, _>(T::zeroed))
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
    pub fn try_alloc_rc<T: Zeroable>(&self) -> Result<LocalRc<T, A>, AllocError> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_rc_with::<T, _>(T::zeroed))
    }

    /// Allocates a zero-initialized slice with shared ownership.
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
    #[must_use]
    pub fn alloc_slice_rc<T: Zeroable>(&self, len: usize) -> LocalRc<[T], A> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::zeroed())
        })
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
    pub fn try_alloc_slice_rc<T: Zeroable>(&self, len: usize) -> Result<LocalRc<[T], A>, AllocError> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::zeroed())
        })
    }

    /// Allocates a zero-initialized slice in a detached box.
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
    /// Panics if the backing allocator fails, the requested length produces an
    /// unrepresentable allocation layout, or `T` requires alignment of 32 KiB
    /// or greater.
    #[must_use]
    pub fn alloc_slice_box<T: Zeroable>(&self, len: usize) -> LocalBox<[T], A> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
        })
        .expect("bytemuck: arena allocation failed")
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
    pub fn try_alloc_slice_box<T: Zeroable>(&self, len: usize) -> Result<LocalBox<[T], A>, AllocError> {
        LocalArena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::zeroed())
        })
    }
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use crate::LocalArena;
    use crate::tests_support::{ChunkOverAligned, SmartPtrOverAligned};

    #[test]
    fn allocation_entry_points_accept_alignments_below_production_caps() {
        let arena = LocalArena::new();
        assert_eq!(arena.bytemuck().try_alloc_box::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.bytemuck().try_alloc_rc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.bytemuck().try_alloc_slice_box::<SmartPtrOverAligned>(4).unwrap().len(), 4);
        assert_eq!(arena.bytemuck().try_alloc_slice_rc::<SmartPtrOverAligned>(4).unwrap().len(), 4);
        assert_eq!(arena.bytemuck().try_alloc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.bytemuck().try_alloc_slice::<ChunkOverAligned>(4).unwrap().len(), 4);

        let _ = arena.bytemuck().alloc_box::<SmartPtrOverAligned>();
        let _ = arena.bytemuck().alloc_rc::<SmartPtrOverAligned>();
        let _ = arena.bytemuck().alloc_slice_box::<SmartPtrOverAligned>(4);
        let _ = arena.bytemuck().alloc_slice_rc::<SmartPtrOverAligned>(4);
        let _ = arena.bytemuck().alloc::<SmartPtrOverAligned>();
        let _ = arena.bytemuck().alloc_slice::<ChunkOverAligned>(4);
    }

    #[test]
    fn parameterized_path_rejects_before_allocating_and_panics_for_infallible_wrappers() {
        let arena = LocalArena::new();
        let chunk_align_cap = align_of::<ChunkOverAligned>();
        let mut smart_called = false;
        let error = LocalArena::<Global>::try_smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(chunk_align_cap, || {
            smart_called = true;
            arena.bytemuck().try_alloc_box::<SmartPtrOverAligned>()
        })
        .unwrap_err();
        assert!(error.is_alignment_too_large());
        assert!(!smart_called);

        let mut chunk_called = false;
        let error = LocalArena::<Global>::try_chunk_alloc_with_cap::<ChunkOverAligned, _>(chunk_align_cap, || {
            chunk_called = true;
            arena.bytemuck().try_alloc_slice::<ChunkOverAligned>(1)
        })
        .unwrap_err();
        assert!(error.is_alignment_too_large());
        assert!(!chunk_called);

        std::panic::catch_unwind(|| {
            LocalArena::<Global>::try_smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(chunk_align_cap, || {
                arena.bytemuck().try_alloc_rc::<SmartPtrOverAligned>()
            })
            .expect("bytemuck allocation failed")
        })
        .unwrap_err();
    }
}
