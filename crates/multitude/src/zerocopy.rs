// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe zero-initialized arena allocations for `zerocopy::FromZeros` types.
//!
//! # Usage
//!
//! Access is through the [`ZerocopyView`] obtained via [`Arena::zerocopy()`](crate::Arena::zerocopy):
//!
//! ```
//! # #[cfg(feature = "zerocopy")] {
//! use multitude::Arena;
//! use zerocopy::FromZeros;
//!
//! #[derive(FromZeros)]
//! struct Header {
//!     version: u32,
//!     flags: u64,
//! }
//!
//! let arena = Arena::new();
//! let header = arena.zerocopy().alloc_arc::<Header>();
//! assert_eq!(header.version, 0);
//! assert_eq!(header.flags, 0);
//! # }
//! ```

use allocator_api2::alloc::{Allocator, Global};
use zerocopy::FromZeros;

use crate::internal::constants::CHUNK_ALIGN;
#[cfg(any(test, feature = "zerocopy"))]
#[doc(inline)]
pub use crate::local_zerocopy::LocalZerocopyView;
use crate::{AllocError, Arc, Arena};

/// Zero-cost view over an [`Arena`] for safe zero-initialized allocation.
///
/// Exposes safe zero-initialized allocation methods for types implementing
/// the marker trait. Obtained via [`Arena`]'s ecosystem-specific accessor.
///
/// ```
/// # #[cfg(feature = "zerocopy")]
/// # fn main() {
/// let arena = multitude::Arena::new();
/// let view: multitude::zerocopy::ZerocopyView<'_> = arena.zerocopy();
/// let value: multitude::Alloc<'_, u32> = view.alloc();
/// assert_eq!(*value, 0);
/// # }
/// # #[cfg(not(feature = "zerocopy"))]
/// # fn main() {}
/// ```
#[derive(Debug)]
pub struct ZerocopyView<'a, A: Allocator + Clone = Global> {
    arena: &'a Arena<A>,
}

impl<'a, A: Allocator + Clone> ZerocopyView<'a, A> {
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
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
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
    #[must_use]
    #[inline]
    pub fn alloc<T: FromZeros>(&self) -> crate::Alloc<'a, T> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_with::<T, _>(T::new_zeroed))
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Alloc<'_, u32> = arena.zerocopy().try_alloc::<u32>()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc<T: FromZeros>(&self) -> Result<crate::Alloc<'a, T>, AllocError> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_with::<T, _>(T::new_zeroed))
    }

    /// Allocates a zero-initialized slice owned by the arena borrow.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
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
    #[must_use]
    #[inline]
    pub fn alloc_slice<T: FromZeros>(&self, len: usize) -> crate::Alloc<'a, [T]> {
        crate::Arena::<A>::try_chunk_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_slice_fill_with(len, |_| T::new_zeroed()))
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
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Alloc<'_, [u32]> = arena.zerocopy().try_alloc_slice(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice<T: FromZeros>(&self, len: usize) -> Result<crate::Alloc<'a, [T]>, AllocError> {
        crate::Arena::<A>::try_chunk_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_slice_fill_with(len, |_| T::new_zeroed()))
    }

    /// Allocates a zero-initialized value in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Box<u32> = arena.zerocopy().alloc_box();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_box<T: FromZeros>(&self) -> crate::Box<T, A> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_box_with::<T, _>(T::new_zeroed))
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Box<u32> = arena.zerocopy().try_alloc_box()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_box<T: FromZeros>(&self) -> Result<crate::Box<T, A>, AllocError> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_box_with::<T, _>(T::new_zeroed))
    }

    /// Allocates a zero-initialized value with thread-safe shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Arc<u32> = arena.zerocopy().alloc_arc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_arc<T: FromZeros + Send + Sync>(&self) -> Arc<T, A>
    where
        A: Send + Sync,
    {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_arc_with::<T, _>(T::new_zeroed))
            .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_arc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Arc<u32> = arena.zerocopy().try_alloc_arc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_arc<T: FromZeros + Send + Sync>(&self) -> Result<Arc<T, A>, AllocError>
    where
        A: Send + Sync,
    {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_arc_with::<T, _>(T::new_zeroed))
    }

    /// Allocates a zero-initialized slice with thread-safe shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Arc<[u32]> = arena.zerocopy().alloc_slice_arc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater (smart-pointer paths cap alignment at half the chunk alignment).
    #[must_use]
    #[inline]
    pub fn alloc_slice_arc<T: FromZeros + Send + Sync>(&self, len: usize) -> Arc<[T], A>
    where
        A: Send + Sync,
    {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_arc::<T, _>(len, |_| T::new_zeroed())
        })
        .expect("zerocopy: arena allocation failed")
    }

    /// Fallible variant of [`Self::alloc_slice_arc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if `T` requires alignment
    /// >= 32 KiB (smart-pointer paths cap alignment at half the chunk alignment).
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Arc<[u32]> = arena.zerocopy().try_alloc_slice_arc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_arc<T: FromZeros + Send + Sync>(&self, len: usize) -> Result<Arc<[T], A>, AllocError>
    where
        A: Send + Sync,
    {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_arc::<T, _>(len, |_| T::new_zeroed())
        })
    }

    /// Allocates a zero-initialized value with single-threaded shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Rc<u32> = arena.zerocopy().alloc_rc();
    /// assert_eq!(*value, 0);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    #[must_use]
    #[inline]
    pub fn alloc_rc<T: FromZeros>(&self) -> crate::Rc<T, A> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_rc_with::<T, _>(T::new_zeroed))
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
    /// let arena = multitude::Arena::new();
    /// let value: multitude::Rc<u32> = arena.zerocopy().try_alloc_rc()?;
    /// assert_eq!(*value, 0);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_rc<T: FromZeros>(&self) -> Result<crate::Rc<T, A>, AllocError> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || self.arena.try_alloc_rc_with::<T, _>(T::new_zeroed))
    }

    /// Allocates a zero-initialized slice with single-threaded shared ownership.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Rc<[u32]> = arena.zerocopy().alloc_slice_rc(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `T` requires alignment of 32 KiB or greater.
    #[must_use]
    #[inline]
    pub fn alloc_slice_rc<T: FromZeros>(&self, len: usize) -> crate::Rc<[T], A> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::new_zeroed())
        })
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
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Rc<[u32]> = arena.zerocopy().try_alloc_slice_rc(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_rc<T: FromZeros>(&self, len: usize) -> Result<crate::Rc<[T], A>, AllocError> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_rc::<T, _>(len, |_| T::new_zeroed())
        })
    }

    /// Allocates a zero-initialized slice in a detached box.
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Box<[u32]> = arena.zerocopy().alloc_slice_box(3);
    /// assert_eq!(&*values, &[0; 3]);
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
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
    pub fn alloc_slice_box<T: FromZeros>(&self, len: usize) -> crate::Box<[T], A> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::new_zeroed())
        })
        .expect("zerocopy: arena allocation failed")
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
    /// # #[cfg(feature = "zerocopy")]
    /// # fn main() -> Result<(), multitude::AllocError> {
    /// let arena = multitude::Arena::new();
    /// let values: multitude::Box<[u32]> = arena.zerocopy().try_alloc_slice_box(3)?;
    /// assert_eq!(&*values, &[0; 3]);
    /// # Ok(())
    /// # }
    /// # #[cfg(not(feature = "zerocopy"))]
    /// # fn main() {}
    /// ```
    #[inline]
    pub fn try_alloc_slice_box<T: FromZeros>(&self, len: usize) -> Result<crate::Box<[T], A>, AllocError> {
        crate::Arena::<A>::try_smart_ptr_alloc_with_cap::<T, _>(CHUNK_ALIGN, || {
            self.arena.try_alloc_slice_fill_with_box::<T, _>(len, |_| T::new_zeroed())
        })
    }
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use crate::Arena;
    use crate::tests_support::{ChunkOverAligned, SmartPtrOverAligned};

    #[test]
    fn allocation_entry_points_accept_alignments_below_production_caps() {
        let arena = Arena::new();
        assert_eq!(arena.zerocopy().try_alloc_box::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.zerocopy().try_alloc_arc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.zerocopy().try_alloc_slice_box::<SmartPtrOverAligned>(4).unwrap().len(), 4);
        assert_eq!(arena.zerocopy().try_alloc_slice_arc::<SmartPtrOverAligned>(4).unwrap().len(), 4);
        assert_eq!(arena.zerocopy().try_alloc::<SmartPtrOverAligned>().unwrap().0, 0);
        assert_eq!(arena.zerocopy().try_alloc_slice::<ChunkOverAligned>(4).unwrap().len(), 4);

        let _ = arena.zerocopy().alloc_box::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_arc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice_box::<SmartPtrOverAligned>(4);
        let _ = arena.zerocopy().alloc_slice_arc::<SmartPtrOverAligned>(4);
        let _ = arena.zerocopy().alloc::<SmartPtrOverAligned>();
        let _ = arena.zerocopy().alloc_slice::<ChunkOverAligned>(4);
    }

    #[test]
    fn parameterized_zerocopy_path_rejects_before_allocating_and_panics_for_infallible_wrappers() {
        let arena = Arena::new();
        let chunk_align_cap = align_of::<ChunkOverAligned>();
        let mut smart_called = false;
        let error = Arena::<Global>::try_smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(chunk_align_cap, || {
            smart_called = true;
            arena.zerocopy().try_alloc_box::<SmartPtrOverAligned>()
        })
        .unwrap_err();
        assert!(error.is_alignment_too_large());
        assert!(!smart_called);

        let mut chunk_called = false;
        let error = Arena::<Global>::try_chunk_alloc_with_cap::<ChunkOverAligned, _>(chunk_align_cap, || {
            chunk_called = true;
            arena.zerocopy().try_alloc_slice::<ChunkOverAligned>(1)
        })
        .unwrap_err();
        assert!(error.is_alignment_too_large());
        assert!(!chunk_called);

        std::panic::catch_unwind(|| {
            Arena::<Global>::try_smart_ptr_alloc_with_cap::<SmartPtrOverAligned, _>(chunk_align_cap, || {
                arena.zerocopy().try_alloc_arc::<SmartPtrOverAligned>()
            })
            .expect("zerocopy allocation failed")
        })
        .unwrap_err();
    }
}
