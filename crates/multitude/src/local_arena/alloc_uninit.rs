// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Uninitialized / zeroed allocation API on [`LocalArena`].
//!
//! All public methods are documented on [`LocalArena`] itself; this file
//! groups the `alloc_uninit_*` / `alloc_zeroed_*` family together to
//! keep the central `mod.rs` smaller.

use core::mem::MaybeUninit;
use core::pin::Pin;

use allocator_api2::alloc::Allocator;

use super::LocalArena;
use crate::local_box::LocalBox;
use crate::local_rc::LocalRc;
use crate::{Alloc, AllocError};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate uninitialized space for a `T`, returning `Alloc<MaybeUninit<T>>`.
    ///
    /// The arena-lifetime analog of [`Self::alloc_uninit_box`]: write the value
    /// (e.g. via [`MaybeUninit::write`]) then read it back with
    /// [`MaybeUninit::assume_init_mut`].
    ///
    /// The slot holds `MaybeUninit<T>`, which has no drop glue, so the inner
    /// value's destructor is **never** run, even when the [`Alloc`] is dropped.
    /// If you need drop-on-drop semantics use [`Self::alloc`] / [`Self::alloc_with`],
    /// or freeze into a [`LocalBox`](crate::LocalBox) / [`LocalRc`](crate::LocalRc) / [`LocalRc`](crate::LocalRc).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_uninit`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut value = arena.alloc_uninit::<u32>();
    /// value.write(42);
    /// assert_eq!(unsafe { value.assume_init_ref() }, &42);
    /// ```
    pub fn alloc_uninit<T>(&self) -> Alloc<'_, MaybeUninit<T>> {
        self.alloc_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Fallible variant of [`Self::alloc_uninit`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(mut value) = arena.try_alloc_uninit::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// value.write(42);
    /// assert_eq!(unsafe { value.assume_init_ref() }, &42);
    /// ```
    pub fn try_alloc_uninit<T>(&self) -> Result<Alloc<'_, MaybeUninit<T>>, AllocError> {
        self.try_alloc_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Like [`Self::alloc_uninit`] but the value bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_zeroed`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed<T>(&self) -> Alloc<'_, MaybeUninit<T>> {
        self.alloc_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Fallible variant of [`Self::alloc_zeroed`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed<T>(&self) -> Result<Alloc<'_, MaybeUninit<T>>, AllocError> {
        self.try_alloc_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Allocate an uninitialized `[MaybeUninit<T>]` of length `len`.
    ///
    /// The arena-lifetime analog of [`Self::alloc_uninit_slice_box`]. Each
    /// element's destructor is never run (see [`Self::alloc_uninit`]).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_uninit_slice`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_slice::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn alloc_uninit_slice<T>(&self, len: usize) -> Alloc<'_, [MaybeUninit<T>]> {
        self.alloc_slice_fill_with::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Fallible variant of [`Self::alloc_uninit_slice`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_slice::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn try_alloc_uninit_slice<T>(&self, len: usize) -> Result<Alloc<'_, [MaybeUninit<T>]>, AllocError> {
        self.try_alloc_slice_fill_with::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Like [`Self::alloc_uninit_slice`] but the slice bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_zeroed_slice`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_slice::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_slice<T>(&self, len: usize) -> Alloc<'_, [MaybeUninit<T>]> {
        self.alloc_slice_fill_with::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }

    /// Fallible variant of [`Self::alloc_zeroed_slice`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_slice::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_slice<T>(&self, len: usize) -> Result<Alloc<'_, [MaybeUninit<T>]>, AllocError> {
        self.try_alloc_slice_fill_with::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate uninitialized `T` storage in an arena-backed [`LocalBox`](crate::LocalBox). The caller must
    /// initialize the value (e.g., via [`MaybeUninit::write`]) before
    /// calling [`LocalBox::<MaybeUninit<T>, A>::assume_init`].
    ///
    /// Dropping `LocalBox<MaybeUninit<T>>` without `assume_init` is sound and does
    /// not run `T::drop` (`MaybeUninit<T>` has no drop glue).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_uninit_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_box::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```
    pub fn alloc_uninit_box<T>(&self) -> LocalBox<MaybeUninit<T>, A> {
        self.alloc_box_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Fallible variant of [`Self::alloc_uninit_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_box::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```
    pub fn try_alloc_uninit_box<T>(&self) -> Result<LocalBox<MaybeUninit<T>, A>, AllocError> {
        self.try_alloc_box_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Like [`Self::alloc_uninit_box`] but the value bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_zeroed_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_box::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_box<T>(&self) -> LocalBox<MaybeUninit<T>, A> {
        self.alloc_box_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Fallible variant of [`Self::alloc_zeroed_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_box::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_box<T>(&self) -> Result<LocalBox<MaybeUninit<T>, A>, AllocError> {
        self.try_alloc_box_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Allocate uninitialized `T` storage in an arena-backed [`LocalRc`](crate::LocalRc).
    ///
    /// Dropping `LocalRc<MaybeUninit<T>>` without `assume_init` is sound
    /// (`MaybeUninit<T>` has no drop glue); after
    /// `assume_init`, dropping the last `LocalRc<T>` runs `T::drop` eagerly
    /// via `drop_in_place::<T>` (see [`LocalRc`](crate::LocalRc)'s per-pointer
    /// reference counting).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_uninit_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_rc::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```

    /// Fallible variant of [`Self::alloc_uninit_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_rc::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```

    /// Like [`Self::alloc_uninit_rc`] but the value bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_zeroed_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_rc::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```

    /// Fallible variant of [`Self::alloc_zeroed_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_rc::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```

    /// Allocate `len` uninitialized `T` slots in an arena-backed [`LocalRc`](crate::LocalRc).
    ///
    /// Dropping `LocalRc<[MaybeUninit<T>]>`
    /// without `assume_init` is sound (`MaybeUninit<T>` has no drop
    /// glue); after `assume_init`, dropping the last `LocalRc<[T]>` runs the
    /// element destructors eagerly via `drop_in_place::<[T]>` (see
    /// [`LocalRc`](crate::LocalRc)'s per-pointer reference counting).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_uninit_slice_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_slice_rc::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// ```

    /// Fallible variant of [`Self::alloc_uninit_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_slice_rc::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// ```

    /// Like [`Self::alloc_uninit_slice_rc`] but the slice bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_zeroed_slice_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_slice_rc::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```

    /// Fallible variant of [`Self::alloc_zeroed_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_slice_rc::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```

    // ===== `LocalRc<MaybeUninit<T>>` / `LocalRc<[MaybeUninit<T>]>` mirror =====

    /// Allocate uninitialized `T` storage in an arena-backed [`LocalRc`](crate::LocalRc). See [`Self::alloc_uninit_rc`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_rc::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```
    pub fn alloc_uninit_rc<T>(&self) -> LocalRc<MaybeUninit<T>, A> {
        self.alloc_rc_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Fallible variant of [`Self::alloc_uninit_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_rc::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// ```
    pub fn try_alloc_uninit_rc<T>(&self) -> Result<LocalRc<MaybeUninit<T>, A>, AllocError> {
        self.try_alloc_rc_with::<MaybeUninit<T>, _>(MaybeUninit::uninit)
    }

    /// Like [`Self::alloc_uninit_rc`] but the value bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_rc::<u32>();
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_rc<T>(&self) -> LocalRc<MaybeUninit<T>, A> {
        self.alloc_rc_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Fallible variant of [`Self::alloc_zeroed_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_rc::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(core::mem::size_of_val(&*value), core::mem::size_of::<u32>());
    /// assert_eq!(unsafe { *(&*value).as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_rc<T>(&self) -> Result<LocalRc<MaybeUninit<T>, A>, AllocError> {
        self.try_alloc_rc_with::<MaybeUninit<T>, _>(MaybeUninit::zeroed)
    }

    /// Allocate `len` uninitialized `T` slots in an arena-backed [`LocalRc`](crate::LocalRc). See [`Self::alloc_uninit_slice_rc`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_slice_rc::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn alloc_uninit_slice_rc<T>(&self, len: usize) -> LocalRc<[MaybeUninit<T>], A> {
        self.alloc_slice_fill_with_rc::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Fallible variant of [`Self::alloc_uninit_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_slice_rc::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn try_alloc_uninit_slice_rc<T>(&self, len: usize) -> Result<LocalRc<[MaybeUninit<T>], A>, AllocError> {
        self.try_alloc_slice_fill_with_rc::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Like [`Self::alloc_uninit_slice_rc`] but the slice bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_slice_rc::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_slice_rc<T>(&self, len: usize) -> LocalRc<[MaybeUninit<T>], A> {
        self.alloc_slice_fill_with_rc::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }

    /// Fallible variant of [`Self::alloc_zeroed_slice_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_slice_rc::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_slice_rc<T>(&self, len: usize) -> Result<LocalRc<[MaybeUninit<T>], A>, AllocError> {
        self.try_alloc_slice_fill_with_rc::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }

    /// Allocate `len` uninitialized `T` slots in an arena-backed [`LocalBox`](crate::LocalBox).
    ///
    /// Dropping `LocalBox<[MaybeUninit<T>]>` without `assume_init` is sound and does
    /// not run any element destructors (`MaybeUninit<T>` has no drop glue).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_uninit_slice_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_slice_box::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn alloc_uninit_slice_box<T>(&self, len: usize) -> LocalBox<[MaybeUninit<T>], A> {
        self.alloc_slice_fill_with_box::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Fallible variant of [`Self::alloc_uninit_slice_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_slice_box::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// ```
    pub fn try_alloc_uninit_slice_box<T>(&self, len: usize) -> Result<LocalBox<[MaybeUninit<T>], A>, AllocError> {
        self.try_alloc_slice_fill_with_box::<MaybeUninit<T>, _>(len, |_| MaybeUninit::uninit())
    }

    /// Like [`Self::alloc_uninit_slice_box`] but the slice bytes are zeroed.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// Use [`Self::try_alloc_zeroed_slice_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_slice_box::<u32>(2);
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_slice_box<T>(&self, len: usize) -> LocalBox<[MaybeUninit<T>], A> {
        self.alloc_slice_fill_with_box::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }

    /// Fallible variant of [`Self::alloc_zeroed_slice_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_slice_box::<u32>(2) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.len(), 2);
    /// assert_eq!(unsafe { *value[0].as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_slice_box<T>(&self, len: usize) -> Result<LocalBox<[MaybeUninit<T>], A>, AllocError> {
        self.try_alloc_slice_fill_with_box::<MaybeUninit<T>, _>(len, |_| MaybeUninit::zeroed())
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate uninitialized `T` storage in a pinned [`LocalBox`](crate::LocalBox). Pair with
    /// [`LocalBox::assume_init_pin`](crate::LocalBox::assume_init_pin) once
    /// initialization completes to obtain `Pin<LocalBox<T, A>>` without
    /// ever moving the value off-arena.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if `align_of::<T>()`
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_uninit_box_pin::<u32>();
    /// assert_eq!(
    ///     core::mem::size_of_val(value.as_ref().get_ref()),
    ///     core::mem::size_of::<u32>()
    /// );
    /// ```
    pub fn alloc_uninit_box_pin<T>(&self) -> Pin<LocalBox<MaybeUninit<T>, A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(self.alloc_uninit_box::<T>())
    }

    /// Fallible variant of [`Self::alloc_uninit_box_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_uninit_box_pin::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(
    ///     core::mem::size_of_val(value.as_ref().get_ref()),
    ///     core::mem::size_of::<u32>()
    /// );
    /// ```
    pub fn try_alloc_uninit_box_pin<T>(&self) -> Result<Pin<LocalBox<MaybeUninit<T>, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_uninit_box::<T>().map(LocalBox::into_pin)
    }

    /// Zeroed pinned uninit variant of [`Self::alloc_uninit_box_pin`].
    ///
    /// # Panics
    ///
    /// See [`Self::alloc_uninit_box_pin`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_zeroed_box_pin::<u32>();
    /// assert_eq!(
    ///     core::mem::size_of_val(value.as_ref().get_ref()),
    ///     core::mem::size_of::<u32>()
    /// );
    /// assert_eq!(unsafe { *value.as_ref().get_ref().as_ptr() }, 0);
    /// ```
    pub fn alloc_zeroed_box_pin<T>(&self) -> Pin<LocalBox<MaybeUninit<T>, A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(self.alloc_zeroed_box::<T>())
    }

    /// Fallible variant of [`Self::alloc_zeroed_box_pin`].
    ///
    /// # Errors
    ///
    /// See [`Self::alloc_uninit_box_pin`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_zeroed_box_pin::<u32>() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(
    ///     core::mem::size_of_val(value.as_ref().get_ref()),
    ///     core::mem::size_of::<u32>()
    /// );
    /// assert_eq!(unsafe { *value.as_ref().get_ref().as_ptr() }, 0);
    /// ```
    pub fn try_alloc_zeroed_box_pin<T>(&self) -> Result<Pin<LocalBox<MaybeUninit<T>, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_zeroed_box::<T>().map(LocalBox::into_pin)
    }
}
