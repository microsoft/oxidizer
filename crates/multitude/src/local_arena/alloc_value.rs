// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scalar value allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself.

use core::mem;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::internal::chunk_ref::{ChunkRef, SmartSlotReservation, initialize_smart_slot};
use crate::internal::local_chunk::LocalChunk;
use crate::internal::thin_dst;
use crate::internal::thin_dst::LocalStrong;
use crate::internal::uninit::Uninit;
use crate::local_arena::ExpectAlloc;
use crate::local_arena::reserve::SmartReservation;
use crate::{Alloc, AllocError, LocalArena, LocalBox, LocalRc};

/// Worst-case bytes consumed by a single value allocation of type `T` in
/// a chunk: value bytes + alignment padding.
const fn worst_case_payload<T>() -> usize {
    mem::size_of::<T>().saturating_add(mem::align_of::<T>())
}

fn tag_refill_hint<T>() -> usize {
    worst_case_payload::<T>()
}

#[test]
fn zero_sized_shared_tag_refill_plan_is_exactly_one_byte() {
    assert_eq!(tag_refill_hint::<()>(), 1);
}

#[test]
fn tag_refill_hint_retains_the_alignment_of_zero_sized_values() {
    #[repr(align(8192))]
    struct WideZst;

    assert_eq!(tag_refill_hint::<WideZst>(), 8192);
}

/// Worst-case bytes consumed by a single strong-prefixed value allocation
/// under policy `S`: the local strong-count prefix, value bytes, and front
/// alignment slack (`S::block_align`).
/// Using `S::block_align` keeps the hint tight for `LocalRc`'s sub-4-byte alignments
/// instead of over-budgeting at the `LocalRc` 4-byte strong-count floor. (`LocalBox` is
/// not strong-prefixed — it allocates through the separate non-prefixed path.)
fn worst_case_strong_payload<S: thin_dst::Strong, T>() -> usize {
    let align = mem::align_of::<T>();
    // #[gamma::skip(cond.always_false, literal.int_increment, literal.int_decrement, reason = "Zero-sized values use a one-byte payload tag and nonzero-sized values retain their actual size; the adjacent constants only change conservative refill slack.")]
    let value_bytes = if mem::size_of::<T>() == 0 { 1 } else { mem::size_of::<T>() };
    // #[gamma::skip(expr.decrement, expr.increment, literal.int_increment, reason = "The strong-payload calculation is a conservative refill hint; adjacent slack values cannot alter the initialized value or pointer family.")]
    thin_dst::strong_prefix_bytes_for(align, 0)
        .saturating_add(value_bytes)
        .saturating_add(S::block_align(align))
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate `value` in a non-atomic, reference-counted [`LocalRc`].
    ///
    /// `LocalRc` is [`!Send`](Send) and [`!Sync`](Sync), so
    /// `T` needs no `Send`/`Sync` bound, clone/drop are cheaper (non-atomic),
    /// and `str`/`[u8]` pack slightly tighter.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_rc(String::from("local"));
    /// assert_eq!(&*value, "local");
    /// ```
    pub fn alloc_rc<T>(&self, value: T) -> LocalRc<T, A> {
        self.try_alloc_rc_with::<T, _>(move || value).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_rc`].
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
    /// let Ok(value) = arena.try_alloc_rc(10) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 10);
    /// ```
    pub fn try_alloc_rc<T>(&self, value: T) -> Result<LocalRc<T, A>, AllocError> {
        self.try_alloc_rc_with::<T, _>(move || value)
    }

    /// Allocate the result of `f` in a chunk and return an [`LocalRc`].
    ///
    /// See [`Self::alloc_rc`]. Storage is reserved before `f` runs, then its
    /// result is moved into that storage.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_rc_with`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_rc_with(|| 11);
    /// assert_eq!(*value, 11);
    /// ```
    pub fn alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> LocalRc<T, A> {
        self.try_alloc_rc_with::<T, F>(f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_rc_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates panics from `f`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_rc_with(|| 12) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 12);
    /// ```
    pub fn try_alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalRc<T, A>, AllocError> {
        self.impl_alloc_smart_prefixed_with::<T, F>(f)
    }

    /// Allocate `value` and return an owned, mutable [`LocalBox`] smart pointer.
    ///
    /// `Drop` runs `T::drop` immediately when the smart pointer is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_box(13);
    /// assert_eq!(*value, 13);
    /// ```
    pub fn alloc_box<T>(&self, value: T) -> LocalBox<T, A> {
        (self.impl_alloc_box_with::<T, _>(move || value)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_box`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator cannot satisfy the request. The supplied `value` is
    /// dropped on failure.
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
    /// let Ok(value) = arena.try_alloc_box(14) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 14);
    /// ```
    pub fn try_alloc_box<T>(&self, value: T) -> Result<LocalBox<T, A>, AllocError> {
        self.impl_alloc_box_with::<T, _>(move || value)
    }

    /// Moves a closure-produced value into arena storage before returning a
    /// mutable [`LocalBox`].
    ///
    /// `Drop` runs `T::drop` immediately when the smart pointer is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the scalar alignment
    /// rule described by [`Self::alloc`] rejects `T`. A panic from `f`
    /// propagates without returning an owner, and the arena does not promise
    /// to undo storage reserved before it. Use [`Self::try_alloc_box_with`] for
    /// a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_box_with(|| String::from("boxed"));
    /// assert_eq!(&*value, "boxed");
    /// ```
    pub fn alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> LocalBox<T, A> {
        (self.impl_alloc_box_with::<T, F>(f)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_box_with`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator fails. The closure is not called on allocator failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates panics from `f`; no owner is returned.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_box_with(|| 15) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 15);
    /// ```
    pub fn try_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalBox<T, A>, AllocError> {
        self.impl_alloc_box_with::<T, F>(f)
    }

    /// Allocate `value` in a pinned [`LocalBox<T, A>`](crate::LocalBox).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_box_pin(16);
    /// assert_eq!(*value, 16);
    /// ```
    pub fn alloc_box_pin<T>(&self, value: T) -> Pin<LocalBox<T, A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(self.alloc_box(value))
    }

    /// Fallible variant of [`Self::alloc_box_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_box_pin(17) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 17);
    /// ```
    pub fn try_alloc_box_pin<T>(&self, value: T) -> Result<Pin<LocalBox<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_box(value).map(LocalBox::into_pin)
    }

    /// Allocate the result of `f` in a pinned [`LocalBox<T, A>`](crate::LocalBox).
    ///
    /// The closure returns an ordinary value, which is moved into its final
    /// allocation before the owner is pinned. This is not a pin-initialization
    /// protocol and cannot construct self-references to the final address.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_box_pin_with(|| 18);
    /// assert_eq!(*value, 18);
    /// ```
    pub fn alloc_box_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<LocalBox<T, A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(self.alloc_box_with(f))
    }

    /// Fallible variant of [`Self::alloc_box_pin_with`].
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
    /// let Ok(value) = arena.try_alloc_box_pin_with(|| 19) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 19);
    /// ```
    pub fn try_alloc_box_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<LocalBox<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_box_with(f).map(LocalBox::into_pin)
    }

    /// Allocate `value` and return a pinned [`LocalRc<T, A>`](crate::LocalRc).
    /// Pinning is preserved across `LocalRc::clone`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_rc_pin(24);
    /// assert_eq!(*value, 24);
    /// ```
    pub fn alloc_rc_pin<T>(&self, value: T) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { LocalRc::pin_fresh(self.alloc_rc(value)) }
    }

    /// Fallible variant of [`Self::alloc_rc_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_rc_pin(25) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 25);
    /// ```
    pub fn try_alloc_rc_pin<T>(&self, value: T) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_rc(value).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { LocalRc::pin_fresh(owner) }
        })
    }

    /// Allocate the result of `f` in a pinned [`LocalRc<T, A>`](crate::LocalRc).
    ///
    /// The closure result is moved into its final allocation before pinning;
    /// this is not a pin-initialization protocol.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_rc_pin_with(|| 26);
    /// assert_eq!(*value, 26);
    /// ```
    pub fn alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { LocalRc::pin_fresh(self.alloc_rc_with(f)) }
    }

    /// Fallible variant of [`Self::alloc_rc_pin_with`].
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
    /// let Ok(value) = arena.try_alloc_rc_pin_with(|| 27) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 27);
    /// ```
    pub fn try_alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_rc_with(f).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { LocalRc::pin_fresh(owner) }
        })
    }

    /// Bump-allocate `value` in an arena-lifetime [`Alloc`] handle.
    ///
    /// This is the cheapest owning allocation multitude offers — no
    /// refcount, no per-pointer bookkeeping. The borrow checker bounds the
    /// returned handle to the arena's lifetime.
    ///
    /// The returned [`Alloc<T>`](Alloc) dereferences to `T` and runs `T`'s
    /// destructor when dropped. Forgetting the handle skips its destructor;
    /// reset and arena teardown do not run it. For an escapable, refcounted
    /// owner that can outlive the arena, use [`Self::alloc_box`] instead.
    ///
    /// The arena keeps the value's backing chunk alive until reset or drop.
    /// Other allocations in the same chunk follow normal per-chunk reclamation
    /// rules and may extend its life past the arena via escape-capable smart
    /// pointers. The value's memory is reclaimed in bulk at [`Self::reset`] or
    /// arena drop, regardless of when the [`Alloc`] handle is dropped.
    ///
    /// # Scalar alignment
    ///
    /// Scalar `Alloc` values and detached `LocalBox` or `LocalRc` owners reject
    /// alignments at or above the arena's smart-pointer alignment limit. The
    /// limit keeps a payload within the chunk region used to recover its
    /// header.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut x = arena.alloc(42);
    /// let mut y = arena.alloc(100);
    /// *x += 1;
    /// *y += 1;
    /// assert_eq!(*x, 43);
    /// assert_eq!(*y, 101);
    /// ```
    pub fn alloc<T>(&self, value: T) -> Alloc<'_, T> {
        self.impl_alloc_value_with::<T, _>(move || value).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc`].
    ///
    /// Returns [`AllocError`] instead of panicking if allocation fails. The
    /// supplied value is dropped on failure. See [`Self::alloc`] for the shared
    /// scalar alignment rule and full semantics.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or the scalar
    /// alignment rule described by [`Self::alloc`] rejects the type.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc(28) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 28);
    /// ```
    pub fn try_alloc<T>(&self, value: T) -> Result<Alloc<'_, T>, AllocError> {
        self.impl_alloc_value_with::<T, _>(move || value)
    }

    /// Bump-allocate the result of `f`.
    ///
    /// Storage is reserved before `f` runs, then its result is moved into that
    /// storage. The returned [`Alloc`] handle's lifetime is tied to `&self`.
    /// See [`Self::alloc`] for full semantics.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if [`Self::alloc`]'s scalar
    /// alignment rule rejects `T`.
    /// Use [`Self::try_alloc_with`] for a fallible variant.
    ///
    /// Propagates a panic from `f`; no value is returned. The arena does not
    /// promise to undo storage reserved before the panic.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_with(|| String::from("built by closure"));
    /// assert_eq!(&*value, "built by closure");
    /// ```
    pub fn alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Alloc<'_, T> {
        self.impl_alloc_value_with::<T, F>(f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_with`].
    ///
    /// Returns [`AllocError`] instead of panicking if the backing allocator
    /// fails. The closure is not called on allocator failure.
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
    /// let Ok(value) = arena.try_alloc_with(|| 29) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 29);
    /// ```
    pub fn try_alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T>, AllocError> {
        self.impl_alloc_value_with::<T, F>(f)
    }

    /// Shared body for the scalar entry points (`alloc`, `try_alloc`,
    /// `alloc_with`, `try_alloc_with`): bump-allocate one `T`, write it, and
    /// adopt the slot into an owning [`Alloc`] handle.
    fn impl_alloc_value_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T>, AllocError> {
        let slot = self.alloc_value_with_raw::<T, F>(f)?;
        // SAFETY: `alloc_value_with_raw` returns the unique `&mut T` for a
        // freshly-written arena slot that the arena hands out exactly once and
        // never drops itself, so `Alloc` may take ownership and run its
        // destructor exactly once on drop.
        Ok(unsafe { Alloc::from_mut(slot) })
    }

    /// Raw scalar allocation returning the bare arena `&mut T` (before adoption
    /// into [`Alloc`]). Split out so the single `Alloc::from_mut` lives in
    /// [`Self::impl_alloc_value_with`].
    fn alloc_value_with_raw<T, F: FnOnce() -> T>(&self, f: F) -> Result<&mut T, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        // `f` is moved into exactly one of the in-chunk or fallback paths.
        if let Some(u) = self.try_reserve_local::<T>() {
            return Ok(u.init(f()));
        }
        self.alloc_value_refill_with::<T, F>(f)
    }

    /// Cold continuation of [`Self::impl_alloc_value_with`]: refill the current
    /// chunk (or fall back to a dedicated oversized chunk) and retry until the
    /// reservation succeeds or the backing allocator fails.
    #[cold]
    fn alloc_value_refill_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<&mut T, AllocError> {
        // `f` is only invoked on the success arms that `return`, so it
        // is never moved on the fall-through path.
        loop {
            if let Some(u) = self.try_reserve_local::<T>() {
                return Ok(u.init(f()));
            }
            let wcp = worst_case_payload::<T>();
            if self.is_oversized(wcp) {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative hints preserve the dedicated value allocation and its initialized payload")]
                return self.alloc_oversized_value_with::<T, F>(wcp, f);
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
            self.refill(wcp)?;
        }
    }

    /// Out-of-line oversized-value fallback for
    /// [`Self::impl_alloc_value_with`], retaining the chunk after direct
    /// initialization.
    #[cold]
    #[allow(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc at the public boundary"
    )]
    fn alloc_oversized_value_with<T, F: FnOnce() -> T>(&self, wcp: usize, f: F) -> Result<&mut T, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative hints still reserve enough dedicated storage for the initialized value")]
        let mutator = self.acquire_oversized_local_mutator(wcp)?;
        let ticket = mutator
            .try_alloc_uninit::<T>()
            .expect("dedicated oversized chunk sized to fit one value");
        let value_ptr = ticket.init_raw(f());
        self.retain_oversized_local_mutator(mutator);
        // SAFETY: the chunk is retained in `retired_local` for the
        // `&self` borrow, so `value_ptr` stays valid; the value is
        // freshly initialized and uniquely held.
        Ok(unsafe { &mut *value_ptr.as_ptr() })
    }

    /// Shared fast-path body for the `alloc_box` family.
    ///
    /// Delegates to [`Self::impl_alloc_smart_with`] and wraps the
    /// resulting value pointer in a [`LocalBox`].
    #[inline(always)]
    fn impl_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalBox<T, A>, AllocError> {
        // SAFETY: `impl_alloc_smart_with` returns a `NonNull<T>` to a
        // freshly-written `T` whose containing chunk has just been
        // bumped by +1 in the new `LocalBox`'s name. `LocalBox` runs `T::drop`
        // eagerly in its own `Drop` and adopts that +1 via
        // `LocalBox::from_raw`.
        self.impl_alloc_smart_with::<T, F>(f)
            .map(|payload| unsafe { LocalBox::from_raw(payload) })
    }

    /// Shared fast-path body for the `alloc_rc` family.
    ///
    /// Unlike [`LocalBox`], a [`LocalRc`](crate::LocalRc) reserves a local strong
    /// reference count in the allocation prefix (initialized to `1`), takes one
    /// chunk reference for the owner, and runs `T::drop` when the strong count
    /// reaches zero.
    #[inline(always)]
    fn impl_alloc_smart_prefixed_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalRc<T, A>, AllocError> {
        let payload = self.alloc_smart_prefixed_with_raw::<T, F>(f)?;
        // SAFETY: `alloc_smart_prefixed_with_raw` returns a thin pointer to a
        // freshly-written `T` whose allocation prefix holds a strong count of 1 and
        // whose hosting chunk it took a `+1` on; the pointer lies in the chunk's
        // first tile. That is exactly `LocalRc::from_raw`'s contract.
        Ok(unsafe { LocalRc::from_raw(payload) })
    }

    /// Raw scalar smart allocation returning the thin payload pointer (before
    /// adoption). Split out so the single `LocalRc::from_raw` call lives in
    /// [`Self::impl_alloc_smart_prefixed_with`].
    #[inline(always)]
    fn alloc_smart_prefixed_with_raw<T, F: FnOnce() -> T>(&self, f: F) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        let mut f = Some(f);
        loop {
            if let Some(reservation) = self.try_reserve_strong_prefixed_value::<T>() {
                let f = f.take().expect("closure taken twice");
                let ptr = initialize_smart_slot(reservation, f);
                // The strong prefix was written (count = 1) and the chunk holds
                // a fresh +1 for this smart-pointer family.
                return Ok(ptr);
            }
            let wcp = worst_case_strong_payload::<LocalStrong, T>();
            // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "Normal and dedicated chunks both satisfy the smart-owner contract; selecting either route is permitted.")]
            if self.is_oversized(wcp) {
                let f = f.take().expect("closure taken twice");
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent hint values only affect conservative chunk selection.")]
                return self.alloc_oversized_smart_prefixed_with::<T, F>(wcp, f);
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent hint values only affect conservative chunk selection.")]
            self.refill(wcp)?;
        }
    }

    /// Bump-allocates `T` in the arena's current chunk for a
    /// [`LocalBox`], takes a +1 refcount on that chunk, and writes the value
    /// into the reservation. [`LocalBox`] runs `T::drop` eagerly in its own
    /// `Drop`.
    ///
    /// Rejects alignments at or above [`LocalArena::smart_ptr_align_cap`]: such
    /// values cannot live inside the first [`CHUNK_ALIGN`] bytes of a
    /// chunk, which would break the header-recovery mask used by the
    /// smart pointers' `Drop` impls.
    #[inline(always)]
    fn impl_alloc_smart_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        #[cfg(debug_assertions)]
        // #[gamma::skip(literal.int_increment, reason = "Debug-only loop-progress counter read solely by debug_assert! to detect non-terminating refill loops")]
        let mut attempts = 0_usize;
        loop {
            #[cfg(debug_assertions)]
            {
                // #[gamma::skip(assign.add_to_sub, stmt.delete_assign, literal.int_decrement, literal.int_increment, reason = "Debug-only loop-progress counter read solely by debug_assert! to detect non-terminating refill loops")]
                attempts += 1;
                // Bound retry iterations in debug builds so any non-progressing
                // refill loop fails deterministically instead of hanging.
                debug_assert!(
                    attempts <= 8,
                    "smart allocation refill loop exceeded maximum retries without reserving payload"
                );
            }
            // A non-drop ZST allocation does not advance the bump cursor
            // (`try_alloc(0, _)` is a no-op), so back-to-back handouts would
            // never refill the chunk. Pre-reserve a byte tag so each handout
            // advances the cursor and bounds the number of handles from one
            // chunk to its capacity.
            // #[gamma::skip(literal.int_increment, reason = "An adjacent extra tag byte still advances the cursor once and preserves the zero-sized owner contract")]
            let can_reserve_payload = const { mem::size_of::<T>() != 0 } || self.current().try_alloc(1, 1).is_some();
            if can_reserve_payload && let Some(reservation) = self.try_reserve_shared::<T>() {
                return Ok(initialize_smart_slot(reservation, f));
            }
            let hint = tag_refill_hint::<T>();
            // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, reason = "The tag and ordinary payload hints are both size plus alignment for zero-sized values, so the two refill branches perform equivalent work.")]
            if const { mem::size_of::<T>() == 0 } {
                // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "The tag refill hint is conservative and only selects storage for a zero-sized value; all selected chunks still provide the required alignment.")]
                if self.is_oversized(hint) {
                    return self.alloc_oversized_smart_with::<T, F>(hint, f);
                }
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative tag hints preserve the refill needed for a zero-sized owner")]
                self.refill(hint)?;
                continue;
            }
            let wcp = worst_case_payload::<T>();
            // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "The refill hint is conservative and chunk selection is not part of the smart-owner contract.")]
            if self.is_oversized(wcp) {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent hint values only affect conservative chunk selection.")]
                return self.alloc_oversized_smart_with::<T, F>(wcp, f);
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
            self.refill(wcp)?;
        }
    }

    /// Cold oversized-`LocalBox` fallback for [`Self::impl_alloc_smart_with`].
    #[cold]
    #[inline(never)]
    fn alloc_oversized_smart_with<T, F: FnOnce() -> T>(
        &self,
        wcp: usize,
        f: F,
    ) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent minimum values still select a dedicated chunk large enough for the value.")]
        let (mutator, _chunk_ptr) = self.acquire_oversized_shared_mutator(wcp)?;
        let ticket = mutator
            .try_alloc_uninit::<T>()
            .expect("dedicated oversized chunk sized to fit one value");
        let reservation = SmartReservation::from_oversized(ticket, &mutator);
        let ptr = initialize_smart_slot(reservation, f);
        // `mutator` drops here, releasing its `+1`. The smart-pointer
        // `chunk_ref` taken above owns the surviving `+1`.
        drop(mutator);
        Ok(ptr)
    }

    /// Cold oversized fallback for [`Self::impl_alloc_smart_prefixed_with`].
    #[cold]
    #[inline(never)]
    fn alloc_oversized_smart_prefixed_with<T, F: FnOnce() -> T>(
        &self,
        wcp: usize,
        f: F,
    ) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent minimum values still select a dedicated chunk large enough for the value.")]
        let (mutator, _chunk_ptr) = self.acquire_oversized_shared_mutator(wcp)?;
        let (ticket, _chunk) = mutator
            .try_alloc_strong_prefixed_value::<LocalStrong, T>()
            .expect("dedicated oversized chunk sized to fit one smart value + strong prefix");
        let reservation = SmartReservation::from_oversized(ticket, &mutator);
        let ptr = initialize_smart_slot(reservation, f);
        drop(mutator);
        // The strong prefix was written (count = 1) and the chunk holds a fresh
        // +1 for this smart-pointer family.
        Ok(ptr)
    }
}

impl<T, A: Allocator + Clone> SmartSlotReservation<T, A, LocalChunk<A>> for SmartReservation<Uninit<'_, T>, A> {
    type Output = crate::internal::thin_dst::LocalPayload<A>;

    #[inline(always)]
    fn initialize<F: FnOnce() -> T>(self, initialize: F) -> Self::Output {
        self.init_payload(|uninit| {
            let value = initialize();
            uninit.init_raw(value)
        })
    }
}

/// Acquires one strong reference on a caller-owned live local chunk and guards it.
#[inline(always)]
pub(crate) fn acquire_chunk_ref_from_mutator<A: Allocator + Clone>(
    mutator: &crate::internal::chunk_mutator::ChunkMutator<A, LocalChunk<A>>,
) -> ChunkRef<A, LocalChunk<A>> {
    let chunk_ptr = mutator
        .chunk_ptr()
        .expect("an oversized smart-pointer reservation requires a live chunk owner");
    acquire_chunk_ref::<A>(chunk_ptr)
}

/// Acquires one strong reference on a live chunk identified by its pointer.
///
/// Prefer [`acquire_chunk_ref_from_mutator`] for allocations held by a
/// [`ChunkMutator`](crate::internal::chunk_mutator::ChunkMutator).
///
/// The caller must keep an owner of `chunk_ptr` live across the increment and
/// guard adoption. Existing raw-pointer users are confined to paths that prove
/// this owner requirement at their call sites.
#[inline(always)]
pub(crate) fn acquire_chunk_ref<A: Allocator + Clone>(chunk_ptr: NonNull<LocalChunk<A>>) -> ChunkRef<A, LocalChunk<A>> {
    // SAFETY: The caller keeps a live owner of this local chunk across the
    // increment. This helper adopts the fresh reference into a guard, which
    // releases it during unwind and transfers it to the owner on success.
    unsafe {
        chunk_ptr.as_ref().inc_ref();
        ChunkRef::<A, LocalChunk<A>>::adopt(chunk_ptr)
    }
}
