// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! DST (unsized) value allocation API on [`LocalArena`].
//!
//! Implements the `alloc_dst_rc` and `alloc_dst_box`
//! families under the `dst` Cargo feature. Slice lengths are stored in the
//! chunk prefix, while trait-object vtable pointers are stored in each
//! smart-pointer handle. `LocalRc` runs `T`'s destructor eagerly on the
//! last clone via `drop_in_place::<T>`; `LocalBox` does so in its own `Drop`.

use core::alloc::Layout;
use core::pin::Pin;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use super::alloc_value::acquire_chunk_ref;
use super::{ExpectAlloc, LocalArena};
use crate::internal::thin_dst::{LocalStrong, Strong, strong_prefix_bytes_for};
use crate::local_box::LocalBox;
use crate::local_rc::LocalRc;
use crate::{AllocError, SmartPointerPointee};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate a possibly-unsized `T` and return a [`LocalBox<T, A>`](crate::LocalBox).
    ///
    /// The resulting [`LocalBox`](crate::LocalBox) is the sole owner, so it runs
    /// `T`'s destructor when it is dropped (the `LocalRc` variants run it
    /// when the last clone is dropped; both are eager).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails, if `layout.align()` is at least
    /// 32 KiB, or if `init` panics.
    ///
    /// If `init` panics after initializing resources, this function does not
    /// run destructors for those partially initialized contents.
    ///
    /// # Safety
    ///
    /// See [`Self::alloc_dst_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let value = unsafe {
    ///     arena.alloc_dst_box::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn alloc_dst_box<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> LocalBox<T, A> {
        // SAFETY: forwarded.
        unsafe { self.impl_alloc_dst_box::<T>(layout, metadata, init) }.expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_dst_box`].
    ///
    /// # Errors
    ///
    /// See [`Self::try_alloc_dst_rc`].
    ///
    /// # Panics
    ///
    /// Panics from the allocator or `init` propagate. If `init` panics after
    /// initializing resources, this function does not run destructors for
    /// those partially initialized contents.
    ///
    /// # Safety
    ///
    /// See [`Self::alloc_dst_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let Ok(value) = (unsafe {
    ///     arena.try_alloc_dst_box::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// }) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn try_alloc_dst_box<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<LocalBox<T, A>, AllocError> {
        // SAFETY: forwarded.
        unsafe { self.impl_alloc_dst_box::<T>(layout, metadata, init) }
    }

    /// Allocate a possibly-unsized `T` in an [`LocalRc<T, A>`](crate::LocalRc).
    ///
    /// The closure `init` receives a typed fat pointer built from the allocated
    /// storage and `metadata`. `T`'s destructor runs when the last clone drops.
    /// `T` needs no `Send` or `Sync` bound.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails, if `layout.align()` is at least
    /// 32 KiB, or if `init` panics.
    ///
    /// If `init` panics after initializing resources, this function does not
    /// run destructors for those partially initialized contents.
    ///
    /// # Safety
    ///
    /// - `layout` must exactly describe the size and alignment of the
    ///   constructed `T` value. For example, use `Layout::array::<U>(n)` for
    ///   `[U]` of length `n`.
    /// - `metadata` must describe that value and agree with `layout`.
    /// - `init` must initialize a valid `T` at the supplied pointer before
    ///   returning normally. Padding bytes need not be initialized.
    /// - `T::Metadata` must use one of Multitude's supported policies: `()` for
    ///   sized values, `usize` for slice-like DSTs, or
    ///   [`ptr_meta::DynMetadata`] for trait-object DSTs.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let value = unsafe {
    ///     arena.alloc_dst_rc::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn alloc_dst_rc<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> LocalRc<T, A> {
        // SAFETY: forwarded.
        unsafe { self.impl_alloc_dst_rc::<T>(layout, metadata, init) }.expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_dst_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `layout.align()` is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Panics from the allocator or `init` propagate. If `init` panics after
    /// initializing resources, this function does not run destructors for
    /// those partially initialized contents.
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let Ok(value) = (unsafe {
    ///     arena.try_alloc_dst_rc::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// }) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn try_alloc_dst_rc<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<LocalRc<T, A>, AllocError> {
        // SAFETY: forwarded.
        unsafe { self.impl_alloc_dst_rc::<T>(layout, metadata, init) }
    }

    /// Reserves a strong-prefixed local slot, initializes it, and wraps it in
    /// a non-atomic [`LocalRc`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    unsafe fn impl_alloc_dst_rc<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<LocalRc<T, A>, AllocError> {
        // SAFETY: forwarded to `impl_alloc_dst_smart`, which shares this
        // method's `layout` / `metadata` / `init` contract and returns the
        // adopted `LocalRc`.
        unsafe { self.impl_alloc_dst_smart::<T>(layout, metadata, init) }
    }

    /// Shared implementation for `alloc_dst_box` / `try_alloc_dst_box`.
    /// Like `impl_alloc_dst_rc` but without the shared strong-count
    /// prefix: [`LocalBox::drop`] runs `drop_in_place::<T>` on the value
    /// pointer (which natively handles `?Sized`).
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_box`].
    unsafe fn impl_alloc_dst_box<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<LocalBox<T, A>, AllocError> {
        if self.rejects_smart_ptr_align(layout.align()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        let meta_bytes = T::ALLOCATION_METADATA_BYTES;
        // Payload starts at the lowest layout-aligned offset >=
        // meta_bytes. For sized T (meta_bytes = 0) payload starts at 0.
        let payload_offset = if meta_bytes == 0 { 0 } else { meta_bytes.max(layout.align()) };
        // Keep the payload pointer inside the reservation for ZSTs.
        let value_bytes = layout.size().max(1);
        // #[gamma::skip(try.propagate_to_unwrap, reason = "A valid Layout has size at most isize::MAX and the preceding smart-pointer alignment check bounds the metadata offset by CHUNK_ALIGN, so their sum fits usize")]
        let total = payload_offset.checked_add(value_bytes).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        // Include alignment slack so the retry fits the chosen chunk.
        let refill_hint = total.saturating_add(layout.align());
        let mut init = Some(init);
        loop {
            if let Some((reservation, chunk_ptr)) = self.current().try_alloc_with_chunk(
                total,
                layout.align().max(
                    // #[gamma::skip(literal.int_decrement, reason = "Layout guarantees a nonzero alignment, so max with zero and max with one are identical")]
                    1,
                ),
            ) {
                let init = init.take().expect("init taken twice");
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                // SAFETY: `reservation` is fresh exclusive storage; metadata
                // is written before `init` receives the fat payload pointer.
                let payload_nn =
                    unsafe { write_dst_prefix_and_init::<T>(reservation.as_non_null(), payload_offset, meta_bytes, metadata, init) };
                let _ = chunk_ref.forget();
                // SAFETY: `payload_nn` references initialized `T`; the
                // hosting chunk holds the new `LocalBox`'s +1.
                return Ok(unsafe { LocalBox::from_raw_with_metadata(crate::internal::thin_dst::LocalPayload::new(payload_nn), metadata) });
            }
            if self.is_oversized(refill_hint) {
                let init = init.take().expect("init taken twice");
                return self.alloc_oversized_shared_with(refill_hint, |mutator, chunk_ptr| {
                    let (reservation, _chunk) = mutator
                        .try_alloc_with_chunk(
                            total,
                            layout.align().max(
                                // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "Layout alignment is nonzero, making max with zero identical; when alignment is one, max with two preserves the first reservation because the fresh chunk's pointer/AtomicU32 header ends on an even address")]
                                1,
                            ),
                        )
                        .expect("dedicated oversized chunk sized to fit DST value + alignment slack");
                    let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                    // SAFETY: `reservation` is fresh exclusive storage from the
                    // dedicated oversized chunk; the DST metadata is written
                    // before `init` receives the fat payload pointer.
                    let payload_nn =
                        unsafe { write_dst_prefix_and_init::<T>(reservation.as_non_null(), payload_offset, meta_bytes, metadata, init) };
                    let _ = chunk_ref.forget();
                    // SAFETY: `payload_nn` references the now-initialized `T`;
                    // the oversized chunk holds the new `LocalBox`'s `+1` (forgotten
                    // above), so `LocalBox::from_raw_with_metadata` adopts sole
                    // ownership.
                    unsafe { LocalBox::from_raw_with_metadata(crate::internal::thin_dst::LocalPayload::new(payload_nn), metadata) }
                });
            }
            self.refill(refill_hint)?;
        }
    }

    /// Reserve a [`LocalStrong`]-prefixed `LocalRc` `T` slot in the current
    /// chunk, including any allocation-resident metadata, run `init` on a typed
    /// fat pointer, and adopt the result into a [`LocalRc`].
    /// The smart pointer's `Drop` runs `drop_in_place::<T>` (which natively
    /// handles `?Sized`) on the last reference.
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    unsafe fn impl_alloc_dst_smart<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<LocalRc<T, A>, AllocError> {
        // SAFETY: forwarded to the raw helper, which shares this method's
        // contract on `layout` / `metadata` / `init`.
        let thin = unsafe { self.alloc_dst_smart_raw::<LocalStrong, T>(layout, metadata, init) }?;
        // SAFETY: `alloc_dst_smart_raw` returns a thin pointer to a
        // fully-initialized `T` with a `LocalStrong` count of 1, and whose
        // hosting chunk it took a `+1` on. The supplied metadata describes that
        // value.
        Ok(unsafe { LocalRc::from_raw_with_metadata(crate::internal::thin_dst::LocalPayload::new(thin), metadata) })
    }

    /// Raw DST smart allocation returning the thin payload pointer (before
    /// adoption). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_dst_smart`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    unsafe fn alloc_dst_smart_raw<S: Strong, T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<NonNull<u8>, AllocError> {
        if self.rejects_smart_ptr_align(layout.align()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        let meta_bytes = T::ALLOCATION_METADATA_BYTES;
        let value_align = layout.align().max(
            // #[gamma::skip(literal.int_decrement, reason = "Layout guarantees a nonzero alignment, so max with zero and max with one are identical")]
            1,
        );
        // Keep the payload pointer inside the reservation for ZSTs.
        let payload_bytes = layout.size().max(1);
        let refill_hint = worst_case_strong_dst::<S>(payload_bytes, value_align, meta_bytes);

        let mut init = Some(init);
        loop {
            if let Some((value_ptr, chunk_ptr)) = self.current().try_alloc_arc_dst::<S>(payload_bytes, value_align, meta_bytes) {
                let init = init.take().expect("init taken twice");
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                // SAFETY: `value_ptr` is fresh payload storage with a
                // strong prefix; metadata is written before `init`.
                let payload_nn = unsafe { write_dst_meta_and_init::<T>(value_ptr, meta_bytes, metadata, init) };
                let _ = chunk_ref.forget();
                return Ok(payload_nn);
            }

            if self.is_oversized(refill_hint) {
                let init = init.take().expect("init taken twice");
                return self.alloc_oversized_shared_with(refill_hint, |mutator, chunk_ptr| {
                    let (value_ptr, _chunk) = mutator
                        .try_alloc_arc_dst::<S>(payload_bytes, value_align, meta_bytes)
                        .expect("dedicated oversized chunk sized to fit DST value + strong prefix");
                    let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                    // SAFETY: `value_ptr` is fresh payload storage with a strong
                    // prefix from the dedicated oversized chunk; the DST metadata
                    // is written before `init` populates the value.
                    let payload_nn = unsafe { write_dst_meta_and_init::<T>(value_ptr, meta_bytes, metadata, init) };
                    let _ = chunk_ref.forget();
                    payload_nn
                });
            }
            self.refill(refill_hint)?;
        }
    }
}

#[cfg(any(test, feature = "dst"))]
impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate a pinned `LocalRc<T, A>` whose `T` has a stable address.
    ///
    /// Trait objects are supported; their vtable is carried in the returned
    /// handle.
    ///
    /// # Panics
    ///
    /// See [`Self::alloc_dst_rc`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let value = unsafe {
    ///     arena.alloc_dst_rc_pin::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn alloc_dst_rc_pin<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { LocalRc::pin_fresh(self.alloc_dst_rc::<T>(layout, metadata, init)) }
    }

    /// Fallible variant of [`Self::alloc_dst_rc_pin`].
    ///
    /// # Errors
    ///
    /// See [`Self::try_alloc_dst_rc`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let Ok(value) = (unsafe {
    ///     arena.try_alloc_dst_rc_pin::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// }) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn try_alloc_dst_rc_pin<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        // SAFETY: forwarded.
        unsafe { self.try_alloc_dst_rc::<T>(layout, metadata, init) }.map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { LocalRc::pin_fresh(owner) }
        })
    }

    /// `Pin` variant of [`Self::alloc_dst_box`].
    ///
    /// Trait objects are supported; their vtable is carried in the returned
    /// handle.
    ///
    /// # Panics
    ///
    /// See [`Self::alloc_dst_box`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::alloc_dst_box`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let value = unsafe {
    ///     arena.alloc_dst_box_pin::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn alloc_dst_box_pin<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Pin<LocalBox<T, A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(unsafe { self.alloc_dst_box::<T>(layout, metadata, init) })
    }

    /// Fallible variant of [`Self::alloc_dst_box_pin`].
    ///
    /// # Errors
    ///
    /// See [`Self::try_alloc_dst_box`].
    ///
    /// # Safety
    ///
    /// Same contract as [`Self::try_alloc_dst_box`].
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "dst")]
    /// # {
    /// use core::alloc::Layout;
    /// let arena = multitude::LocalArena::new();
    /// let source = [1_u32, 2, 3];
    /// let Ok(layout) = Layout::array::<u32>(source.len()) else {
    ///     panic!("slice layout overflow");
    /// };
    /// // SAFETY: the layout, metadata, and initializer describe `source`.
    /// let Ok(value) = (unsafe {
    ///     arena.try_alloc_dst_box_pin::<[u32]>(layout, source.len(), |dst| {
    ///         core::ptr::copy_nonoverlapping(source.as_ptr(), dst.cast::<u32>(), source.len());
    ///     })
    /// }) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &source);
    /// # }
    /// ```
    #[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
    pub unsafe fn try_alloc_dst_box_pin<T: ?Sized + SmartPointerPointee>(
        &self,
        layout: Layout,
        metadata: T::Metadata,
        init: impl FnOnce(*mut T),
    ) -> Result<Pin<LocalBox<T, A>>, AllocError>
    where
        A: 'static,
    {
        // SAFETY: forwarded.
        unsafe { self.try_alloc_dst_box::<T>(layout, metadata, init) }.map(LocalBox::into_pin)
    }
}

/// Worst-case byte budget for a single strong-prefixed DST allocation under
/// policy `S` ([`LocalStrong`](thin_dst::LocalStrong) for `LocalRc`): strong count +
/// allocation metadata + payload + front alignment slack (`S::block_align`).
/// Using `S::block_align` keeps the hint tight for alignments below the local
/// strong count's alignment. (`LocalBox` DST
/// is not strong-prefixed — it uses the separate `impl_alloc_dst_box` path.)
fn worst_case_strong_dst<S: Strong>(payload_bytes: usize, value_align: usize, meta_bytes: usize) -> usize {
    strong_prefix_bytes_for(value_align, meta_bytes)
        .saturating_add(payload_bytes)
        .saturating_add(S::block_align(value_align))
}

/// Write metadata, call `init` on the reconstructed fat pointer, and
/// return the thin payload pointer. Used by strong-prefixed `LocalRc<T>` DSTs.
///
/// # Safety
///
/// - `value_ptr` must be the payload pointer of a strong-prefixed `LocalRc`
///   reservation whose prefix has room for `meta_bytes` immediately
///   before it.
/// - `init` must initialize a valid `T` through the fat pointer it
///   receives.
unsafe fn write_dst_meta_and_init<T: ?Sized + SmartPointerPointee>(
    value_ptr: NonNull<u8>,
    meta_bytes: usize,
    metadata: T::Metadata,
    init: impl FnOnce(*mut T),
) -> NonNull<u8> {
    // SAFETY: per the function contract. The metadata word sits in
    // `[value_ptr - meta_bytes, value_ptr)`, inside the reservation
    // prefix; `write_unaligned` tolerates any alignment. For sized T
    // (meta_bytes == 0) the write is skipped.
    let fat = unsafe {
        // #[gamma::skip(cond.always_true, literal.int_increment, reason = "Metadata is either zero-sized unit or a pointer-sized word, never one byte; writing unit at the valid payload pointer has no effect")]
        if meta_bytes != 0 {
            let prefix_ptr = value_ptr.as_ptr().sub(meta_bytes).cast::<T::Metadata>();
            ptr::write_unaligned(prefix_ptr, metadata);
        }
        ptr_meta::from_raw_parts_mut::<T>(value_ptr.as_ptr().cast::<()>(), metadata)
    };
    // Caller's contract: `init` writes a valid `T` through `fat`. If it
    // panics, callers' `ChunkRef` guard releases the chunk's `+1`.
    init(fat);
    value_ptr
}

/// `LocalBox` DST variant of [`write_dst_meta_and_init`]. `LocalBox` has no
/// strong-count prefix, so the reservation starts at the metadata region.
///
/// # Safety
///
/// - `base` must reference `payload_offset + layout.size()` bytes of
///   exclusively-owned chunk storage aligned to `layout.align()`.
/// - `payload_offset` must equal `meta_bytes.max(layout.align())` when
///   `meta_bytes > 0`, or `0` when `meta_bytes == 0` (sized `T` or trait
///   objects whose metadata lives in the handle rather than in the prefix).
/// - `init` must initialize a valid `T` through the fat pointer.
unsafe fn write_dst_prefix_and_init<T: ?Sized + SmartPointerPointee>(
    base: NonNull<u8>,
    payload_offset: usize,
    meta_bytes: usize,
    metadata: T::Metadata,
    init: impl FnOnce(*mut T),
) -> NonNull<u8> {
    // SAFETY: per the function contract. `byte_add(payload_offset)`
    // stays within the reservation. The prefix at `payload - meta_bytes`
    // lies in `[base, base + payload_offset)`. For sized T (meta_bytes
    // == 0) the prefix write is a no-op.
    let (payload_nn, fat) = unsafe {
        let payload_nn = base.byte_add(payload_offset);
        // #[gamma::skip(cond.always_true, literal.int_increment, reason = "Metadata is either zero-sized unit or a pointer-sized word, never one byte; writing unit at the valid payload pointer has no effect")]
        if meta_bytes != 0 {
            let prefix_ptr = payload_nn.as_ptr().sub(meta_bytes).cast::<T::Metadata>();
            ptr::write_unaligned(prefix_ptr, metadata);
        }
        let fat = ptr_meta::from_raw_parts_mut::<T>(payload_nn.as_ptr().cast::<()>(), metadata);
        (payload_nn, fat)
    };
    // Caller's contract: `init` writes a valid `T` through `fat`. If it
    // panics, callers' `ChunkRef` guard releases the chunk's `+1`.
    init(fat);
    payload_nn
}
