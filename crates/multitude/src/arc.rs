// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(
    clippy::type_repetition_in_bounds,
    reason = "trait-impl `where` clauses are kept uniform across all forwarding impls"
)]

use core::marker::PhantomData;
use core::mem::{self, MaybeUninit};
use core::pin::Pin;
use core::ptr::{self, NonNull};
use core::sync::atomic::Ordering;

use allocator_api2::alloc::{Allocator, Global};

use crate::internal::chunk::Chunk;
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::constants::refcount_overflow_abort;
use crate::internal::thin_dst;
use crate::sync_fence::fence;
use crate::thin_smart_ptr_common::impl_thin_smart_ptr_common;
use crate::vec::Vec;
use crate::{Coercion, HandleMetadata, SmartPointerPointee};

/// Strong-count saturation threshold.
const MAX_STRONG_REFCOUNT: u32 = u32::MAX >> 1;

/// A thread-safe reference-counted smart pointer to a `T` stored in an [`Arena`](crate::Arena).
///
/// Safe to share across threads when `T: Send + Sync`.
///
/// Created via [`Arena::alloc_arc`](crate::Arena::alloc_arc). Cloning is
/// **O(1)** (an atomic reference-count bump, like `std::sync::Arc`). The
/// allocation stays alive across [`Arena::reset`](crate::Arena::reset) and can
/// outlive the arena; `T`'s destructor runs eagerly when the last `Arc` clone
/// is dropped, so nested arena `Arc`s (e.g. `Arc<[Arc<T>]>`) release their
/// storage promptly.
///
/// # Abort
///
/// Cloning aborts the process if the strong reference count exceeds its
/// saturation guard. This prevents reference-count wraparound from allowing
/// the allocation to be freed while handles remain live.
///
/// # Pinning
///
/// Use [`Arena::alloc_arc_pin`](crate::Arena::alloc_arc_pin) to pin a `!Unpin`
/// value during construction. [`Pin::new`] can wrap an existing owner only when
/// `T: Unpin`. Multitude provides no safe conversion for an existing owner of a
/// `!Unpin` value because an ordinary alias may later become unique through
/// [`Arc::get_mut`].
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::{Arc, Arena};
///
/// let arena = Arena::new();
/// let value = arena.alloc_arc(PhantomPinned);
/// let _: Pin<Arc<PhantomPinned>> = value.into();
/// ```
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::Arena;
///
/// let arena = Arena::new();
/// let _ = Pin::new(arena.alloc_arc(PhantomPinned));
/// ```
///
/// Multitude intentionally provides no `assume_init_pin` conversion for
/// `Pin<Arc<MaybeUninit<T>>>`. Initialize first; an address-sensitive value
/// still cannot then be pinned through an existing shared owner:
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::{Arc, Arena};
///
/// let arena = Arena::new();
/// let value = arena.alloc_zeroed_arc::<PhantomPinned>();
/// // SAFETY: PhantomPinned is an inhabited zero-sized type.
/// let value: Arc<PhantomPinned> = unsafe { value.assume_init() };
/// let _: Pin<Arc<PhantomPinned>> = Pin::new(value);
/// ```
///
/// # Example
///
/// ```
/// use std::thread;
///
/// use multitude::Arena;
///
/// let arena = Arena::new();
/// let a = arena.alloc_arc(42_u32);
/// let b = a.clone();
/// let h = thread::spawn(move || *b);
/// assert_eq!(*a, h.join().unwrap());
/// ```
pub struct Arc<
    T: ?Sized + SmartPointerPointee,
    A: Allocator + Clone = Global,
    M: HandleMetadata<T> = <T as SmartPointerPointee>::StoredMetadata,
> {
    /// Pointer to the first byte of the contained value. The chunk header is
    /// recovered by masking. Slice and string lengths live immediately before
    /// the payload; trait-object vtable pointers live in `metadata`.
    ptr: NonNull<u8>,
    /// Per-handle metadata. This is zero-sized for sized values, slices, and
    /// strings; trait-object handles carry their vtable here.
    metadata: M,
    /// Variance + dropck marker. Send/Sync are gated by explicit
    /// unsafe impls below.
    _phantom: PhantomData<(*const T, A)>,
}

// Both the pointee and allocator may be observed through other owners after an
// unwind, so shared-reference unwind safety is required for both traits.
impl<
    T: ?Sized + SmartPointerPointee + core::panic::RefUnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::RefUnwindSafe,
> core::panic::RefUnwindSafe for Arc<T, A, M>
{
}
impl<
    T: ?Sized + SmartPointerPointee + core::panic::RefUnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::RefUnwindSafe,
> core::panic::UnwindSafe for Arc<T, A, M>
{
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> Arc<T, A> {
    /// Builds an `Arc` from a thin payload pointer.
    ///
    /// Allocation-resident metadata must already be initialized. Trait-object
    /// metadata must instead be supplied through [`Self::from_raw_with_metadata`].
    ///
    /// # Safety
    ///
    /// - `thin` must reference the payload of a fully-initialized `T`
    ///   whose storage was bump-allocated from a [`Chunk<A>`] via
    ///   the strong-prefixed `Arc` allocator path: an
    ///   [`AtomicU32`](core::sync::atomic::AtomicU32) strong count shared by
    ///   the allocation's owner family must
    ///   already be initialized in the chunk prefix (see
    ///   [`thin_dst::strong_ref`](crate::internal::thin_dst::strong_ref)),
    ///   and any allocation-resident metadata must match `T`.
    /// - The caller must have just acquired a +1 refcount on that chunk
    ///   for the new `Arc` family, and the strong count must account for
    ///   this handle; the returned `Arc` owns that strong reference and
    ///   releases the chunk +1 (plus runs `T::drop`) when the strong
    ///   count reaches zero.
    /// - `thin` must lie within the first `CHUNK_ALIGN` bytes of the
    ///   chunk so the header-from-mask helper recovers the chunk
    ///   address correctly.
    pub(crate) unsafe fn from_raw(thin: NonNull<u8>) -> Self {
        Self {
            ptr: thin,
            metadata: T::metadata_from_allocation(thin),
            _phantom: PhantomData,
        }
    }

    /// Builds an `Arc` with explicitly supplied pointer metadata.
    ///
    /// # Safety
    ///
    /// `thin` and `metadata` must describe the same initialized `T`, and the
    /// allocation must carry the strong-count and chunk references required by
    /// [`Self::from_raw`].
    pub(crate) unsafe fn from_raw_with_metadata(thin: NonNull<u8>, metadata: T::Metadata) -> Self {
        Self {
            ptr: thin,
            metadata: T::store_metadata(metadata),
            _phantom: PhantomData,
        }
    }

    /// Return the thin chunk pointer to the value's payload.
    ///
    /// The pointer carries chunk-wide
    /// provenance (no `&T` narrowing). Used by string conversions in
    /// `strings/str_impls.rs` to retag between `Arc<str>` and
    /// `Arc<[u8]>` without losing the chunk-recovery borrow-stack tag
    /// the smart pointer's `Drop` walks back through.
    pub(crate) fn thin_ptr(&self) -> NonNull<u8> {
        self.ptr
    }

    /// Pins a freshly-created owner before any ordinary alias can escape.
    ///
    /// # Safety
    ///
    /// No unpinned alias to this allocation may exist or be created.
    pub(crate) unsafe fn pin_fresh(this: Self) -> Pin<Self> {
        // SAFETY: the caller guarantees that no unpinned alias exists or can
        // be created. `Arc::get_mut` can expose the pointee only through an
        // exclusive unpinned owner; moving the handle moves only this handle
        // metadata and leaves the chunk-resident pointee stationary; final
        // drop destroys the pointee in place. `unsize_pin` re-pins the owner
        // before it escapes. Any API that weakens one of these facts requires
        // revisiting this pin construction.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Returns mutable access when this is the only strong owner.
    ///
    /// ```
    /// use multitude::{Arc, Arena};
    ///
    /// let arena = Arena::new();
    /// let mut value = arena.alloc_arc(1_u32);
    /// *Arc::get_mut(&mut value).expect("the owner is unique") = 2;
    /// assert_eq!(*value, 2);
    /// ```
    #[inline]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        let value_align = mem::align_of_val::<T>(&**this);
        // SAFETY: `this` keeps the strong-count prefix alive.
        let strong = unsafe { thin_dst::strong_ref::<T>(this.ptr, value_align) };
        if strong.load(Ordering::Acquire) != 1 {
            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "The default of Option<&mut T> is None.")]
            return None;
        }
        let mut value = this.as_fat_ptr();
        // SAFETY: a strong count of one means no other owner can expose the
        // pointee, and no weak-owner API exists.
        Some(unsafe { value.as_mut() })
    }

    /// True iff both handles point at the same address.
    ///
    /// ```
    /// use multitude::{Arc, Arena};
    ///
    /// let arena = Arena::new();
    /// let first = arena.alloc_arc(7_u32);
    /// let clone = first.clone();
    /// let other = arena.alloc_arc(7_u32);
    /// assert!(Arc::ptr_eq(&first, &clone));
    /// assert!(!Arc::ptr_eq(&first, &other));
    /// ```
    #[inline]
    #[must_use]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        ptr::addr_eq(a.ptr.as_ptr(), b.ptr.as_ptr())
    }
}

impl_thin_smart_ptr_common!(Arc);

impl<T, A: Allocator + Clone> Arc<T, A> {
    /// Converts this owner into a trait-object owner in place.
    ///
    /// The value is neither moved nor reallocated. See [`coerce!`](crate::coerce!)
    /// for the supported trait-object targets.
    ///
    /// Existing sized and erased clones continue sharing the same strong
    /// count. Each erased clone carries its own trait-object vtable.
    #[must_use]
    pub fn unsize<U, F>(this: Self, coercion: Coercion<T, U, F>) -> Arc<U, A>
    where
        U: ?Sized + SmartPointerPointee + ptr_meta::Pointee<Metadata = ptr_meta::DynMetadata<U>>,
        F: FnOnce(*const T) -> *const U,
    {
        let metadata = crate::coerce::unsize_metadata(this.ptr, coercion);
        let payload = this.ptr;
        mem::forget(this);
        // SAFETY: the coercion produced the vtable for the initialized value at
        // `payload`; the consumed handle's strong and chunk references transfer to
        // the returned handle.
        unsafe { Arc::from_raw_with_metadata(payload, metadata) }
    }

    /// Converts this pinned owner into a pinned trait-object owner.
    ///
    /// The value is neither moved nor exposed. See [`coerce!`](crate::coerce!)
    /// for the supported trait-object targets.
    #[must_use]
    pub fn unsize_pin<U, F>(this: Pin<Self>, coercion: Coercion<T, U, F>) -> Pin<Arc<U, A>>
    where
        U: ?Sized + SmartPointerPointee + ptr_meta::Pointee<Metadata = ptr_meta::DynMetadata<U>>,
        F: FnOnce(*const T) -> *const U,
    {
        // SAFETY: the ordinary owner exists only inside this method. `unsize`
        // changes pointer metadata without moving the allocation, and the
        // resulting owner is re-pinned before it can escape.
        unsafe {
            let this = Pin::into_inner_unchecked(this);
            Arc::pin_fresh(Self::unsize(this, coercion))
        }
    }
}

impl<T, A: Allocator + Clone> Arc<MaybeUninit<T>, A> {
    /// Convert an initialized `MaybeUninit<T>` handle into a `T` handle.
    ///
    /// This is O(1), with no copy or allocation.
    ///
    /// # Safety
    ///
    /// The `MaybeUninit<T>` must contain a fully-initialized, valid `T`. The
    /// allocation must come from
    /// [`Arena::alloc_uninit_arc`](crate::Arena::alloc_uninit_arc) or
    /// [`Arena::alloc_zeroed_arc`](crate::Arena::alloc_zeroed_arc).
    ///
    /// This conversion leaves other handles unchanged. To destroy `T`, a
    /// converted `Arc<T>` must be the last handle to drop. If an unconverted
    /// `Arc<MaybeUninit<T>>` drops last, the value is not destroyed.
    ///
    /// ```
    /// use multitude::{Arc, Arena};
    ///
    /// let arena = Arena::new();
    /// let value = arena.alloc_zeroed_arc::<u32>();
    /// // SAFETY: zero is a valid `u32` representation.
    /// let value: Arc<u32> = unsafe { value.assume_init() };
    /// assert_eq!(*value, 0);
    /// ```
    #[inline]
    #[must_use]
    pub unsafe fn assume_init(self) -> Arc<T, A> {
        let thin = self.ptr;
        mem::forget(self);
        // SAFETY: `thin` carries the strong-count prefix and the live
        // reference the consumed handle held; the value is now a valid
        // `T` per the caller's contract. `MaybeUninit<T>` and `T` share
        // size, alignment, and (empty) metadata, so the strong-prefix
        // chunk layout is identical and no rewrite is needed.
        unsafe { Arc::from_raw(thin) }
    }
}

impl<T, A: Allocator + Clone> Arc<[MaybeUninit<T>], A> {
    /// Convert an initialized `Arc<[MaybeUninit<T>]>` into an `Arc<[T]>`.
    ///
    /// O(1) — reinterprets the existing handle in place.
    ///
    /// # Safety
    ///
    /// Every element of the slice must contain a fully-initialized, valid
    /// `T`. The allocation must come from
    /// [`Arena::alloc_uninit_slice_arc`](crate::Arena::alloc_uninit_slice_arc)
    /// or
    /// [`Arena::alloc_zeroed_slice_arc`](crate::Arena::alloc_zeroed_slice_arc).
    ///
    /// This conversion leaves other handles unchanged. To destroy the
    /// elements, a converted `Arc<[T]>` must be the last handle to drop. If an
    /// unconverted `Arc<[MaybeUninit<T>]>` drops last, the elements are not
    /// destroyed.
    ///
    /// ```
    /// use multitude::{Arc, Arena};
    ///
    /// let arena = Arena::new();
    /// let values = arena.alloc_zeroed_slice_arc::<u16>(3);
    /// // SAFETY: zero is a valid `u16` representation.
    /// let values: Arc<[u16]> = unsafe { values.assume_init() };
    /// assert_eq!(&*values, &[0, 0, 0]);
    /// ```
    #[inline]
    #[must_use]
    pub unsafe fn assume_init(self) -> Arc<[T], A> {
        let thin = self.ptr;
        mem::forget(self);
        // SAFETY: `thin` carries the strong-count prefix and the live
        // reference the consumed handle held; every element is now a
        // valid `T`. `[MaybeUninit<T>]` and `[T]` share an identical
        // chunk prefix layout (the slice length, stored as `usize`), so
        // the metadata already in the prefix matches the new fat
        // pointer.
        unsafe { Arc::from_raw(thin) }
    }
}

/// Saturation guard for [`Arc::clone`]: aborts the process when the
/// strong count would overflow, mirroring `std::sync::Arc`.
#[cfg_attr(coverage_nightly, coverage(off))]
#[inline(never)]
#[cold]
fn strong_overflow_abort() -> ! {
    refcount_overflow_abort()
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone, M: HandleMetadata<T>> Clone for Arc<T, A, M> {
    fn clone(&self) -> Self {
        let value_align = mem::align_of_val::<T>(&**self);
        // SAFETY: `self` keeps the value (and its strong-count prefix)
        // alive, so the strong slot is live, aligned, and within the
        // chunk's provenance.
        let strong = unsafe { thin_dst::strong_ref::<T>(self.ptr, value_align) };
        // Relaxed suffices (as `std::sync::Arc`): the new handle need not
        // synchronize until it is dropped.
        let prev = strong.fetch_add(1, Ordering::Relaxed);
        if prev > MAX_STRONG_REFCOUNT {
            strong_overflow_abort();
        }
        Self {
            ptr: self.ptr,
            metadata: self.metadata,
            _phantom: PhantomData,
        }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone, M: HandleMetadata<T>> Drop for Arc<T, A, M> {
    fn drop(&mut self) {
        let value_align = mem::align_of_val::<T>(&**self);
        // SAFETY: the value (and its strong-count prefix) is still live
        // while this handle exists; the strong slot is aligned and
        // within chunk provenance.
        let strong = unsafe { thin_dst::strong_ref::<T>(self.ptr, value_align) };
        // Release so prior accesses happen-before teardown (as `std::sync::Arc`).
        if strong.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        // Last strong reference: Acquire-fence so other handles' writes are
        // visible before we drop the value and release the chunk.
        fence(Ordering::Acquire);
        // Adopt the chunk's +1 *before* `T::drop` so a panicking destructor
        // still releases the chunk via `ChunkRef`'s `Drop` (the in-chunk slot
        // leaks, per the `alloc_arc*` panic semantics).
        //
        // SAFETY: `ptr` is hosted in a 64K-aligned `Chunk` that
        // holds exactly one outstanding +1 for this whole allocation;
        // `from_value_ptr` adopts it. The value is a valid `T` and is
        // dropped exactly once (only on the strong → 0 transition).
        unsafe {
            let _chunk: ChunkRef<A, Chunk<A>> = ChunkRef::from_value_ptr(self.ptr);
            let fat = self.as_fat_ptr();
            ptr::drop_in_place(fat.as_ptr());
        }
    }
}

// SAFETY: same cross-thread invariants as `std::sync::Arc`; the backing
// chunk refcount is atomic and sharing is gated on `T` and `A`.
unsafe impl<T: ?Sized + SmartPointerPointee + Sync + Send, A: Allocator + Clone + Send + Sync, M: HandleMetadata<T>> Send for Arc<T, A, M> {}
// SAFETY: same invariants as the `Send` impl.
unsafe impl<T: ?Sized + SmartPointerPointee + Sync + Send, A: Allocator + Clone + Send + Sync, M: HandleMetadata<T>> Sync for Arc<T, A, M> {}

impl<'a, T, A: Allocator + Clone> From<Vec<'a, T, A>> for Arc<[T], A>
where
    T: Send + Sync,
    A: Send + Sync,
{
    /// Freezes the vector into a fixed-length thread-safe reference-counted
    /// slice while retaining the existing `Send + Sync` construction bounds.
    ///
    /// Generally **O(1)** (reuses the existing storage with no copy), except in
    /// rare edge cases where it falls back to an **O(n)** element move.
    #[inline]
    fn from(v: Vec<'a, T, A>) -> Self {
        v.into_arc_slice()
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

    use super::*;
    use crate::Arena;

    #[test]
    fn max_strong_refcount_is_u32_half_range() {
        assert_eq!(MAX_STRONG_REFCOUNT, u32::MAX >> 1);
        assert_eq!(MAX_STRONG_REFCOUNT, 0x7FFF_FFFF);
    }

    #[test]
    fn clone_at_max_refcount_threshold_does_not_abort() {
        let arena = Arena::new();
        let arc = arena.alloc_arc(0xABCD_u32);
        // SAFETY: `arc` keeps the value and its strong-count prefix live,
        // so the strong slot is aligned and within chunk provenance.
        let strong = unsafe { thin_dst::strong_ref::<u32>(arc.thin_ptr(), mem::align_of::<u32>()) };
        // Force the next clone to observe `prev == MAX_STRONG_REFCOUNT`.
        strong.store(MAX_STRONG_REFCOUNT, Ordering::Relaxed);
        #[expect(
            clippy::redundant_clone,
            reason = "exercising Arc::clone's overflow guard at the threshold is the point of the test"
        )]
        let clone = arc.clone();
        assert_eq!(*clone, 0xABCD);
        // Restore the two live handles before teardown.
        strong.store(2, Ordering::Relaxed);
    }

    #[test]
    #[should_panic(expected = "refcount overflow")]
    fn clone_above_max_refcount_threshold_aborts() {
        let arena = Arena::new();
        let arc = arena.alloc_arc(0xABCD_u32);
        // SAFETY: `arc` keeps the value and its strong-count prefix live,
        // so the strong slot is aligned and within chunk provenance.
        let strong = unsafe { thin_dst::strong_ref::<u32>(arc.thin_ptr(), mem::align_of::<u32>()) };
        strong.store(MAX_STRONG_REFCOUNT + 1, Ordering::Relaxed);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _c = arc.clone();
        }));
        strong.store(1, Ordering::Relaxed);
        resume_unwind(result.expect_err("clone past the threshold must panic"));
    }
}
