// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Local counterpart to [`Rc`](crate::Rc). Keep both owner implementations
//! aligned with the checklist in `docs/IMPLEMENTATION.md`.

use core::marker::PhantomData;
use core::mem::{self, MaybeUninit};
use core::pin::Pin;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::{Allocator, Global};
#[cfg(any(test, feature = "serde"))]
use serde::{Serialize, Serializer};

use crate::internal::chunk_ref::ChunkRef;
use crate::internal::constants::refcount_overflow_abort;
use crate::internal::local_chunk::LocalChunk;
use crate::internal::thin_dst::{self, LocalPayload};
use crate::thin_smart_ptr_common::impl_thin_smart_ptr_common;
use crate::vec::LocalVec;
use crate::{Coercion, HandleMetadata, SmartPointerPointee};

/// Strong-count saturation threshold.
///
/// The threshold implements Multitude's reference-count overflow policy (see
/// `docs/DESIGN.md`, "Reference count overflow") and intentionally matches
/// [`Rc`](crate::Rc).
const MAX_STRONG_REFCOUNT: u32 = u32::MAX >> 1;

/// A single-thread, non-atomic smart pointer to an arena-backed `T`.
///
/// `LocalRc` is the [`!Send`](Send)/[`!Sync`](Sync) local-arena counterpart of
/// [`Rc`](crate::Rc). Both use a compact, non-atomic handle reference count and
/// can outlive the arena. `LocalRc` additionally uses local chunk bookkeeping,
/// so Multitude's own handle and chunk bookkeeping perform no atomic
/// operations. The caller-supplied allocator may use atomics outside
/// Multitude's control.
///
/// - **No `Send`/`Sync` bound on `T`** — `LocalRc` can wrap thread-affine,
///   `!Send`/`!Sync` values (e.g. `LocalRc<RefCell<…>>`) and still be shared (by
///   cloning) within a single thread and outlive the arena.
/// - **Static thread confinement** — the pointer remains `!Send` and `!Sync`
///   even when `T` and its allocator implement those traits.
///
/// Created via [`LocalArena::alloc_rc`](crate::LocalArena::alloc_rc). Cloning is **O(1)**.
/// The value survives [`LocalArena::reset`](crate::LocalArena::reset) and the `LocalRc` can
/// outlive the arena; `T::drop` runs eagerly when the last `LocalRc` clone is dropped.
///
/// # Abort
///
/// Cloning aborts the process if the strong reference count reaches its
/// saturation guard. This prevents reference-count wraparound from allowing
/// the allocation to be freed while handles remain live.
///
/// # Example
///
/// ```
/// use core::cell::RefCell;
///
/// use multitude::LocalArena;
///
/// let shared = {
///     let arena = LocalArena::new();
///     arena.alloc_rc(RefCell::new(5_u32))
/// };
/// let clone = shared.clone();
/// *clone.borrow_mut() = 8;
/// assert_eq!(*shared.borrow(), 8);
/// ```
///
/// # Pinning
///
/// Use [`LocalArena::alloc_rc_pin`](crate::LocalArena::alloc_rc_pin) to pin a `!Unpin`
/// value during construction. [`Pin::new`] can wrap an existing owner only when
/// `T: Unpin`. Multitude provides no safe conversion for an existing owner of a
/// `!Unpin` value because an ordinary alias may later become unique through
/// [`LocalRc::get_mut`].
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::{LocalArena, LocalRc};
///
/// let arena = LocalArena::new();
/// let value = arena.alloc_rc(PhantomPinned);
/// let _: Pin<LocalRc<PhantomPinned>> = value.into();
/// ```
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::LocalArena;
///
/// let arena = LocalArena::new();
/// let _ = Pin::new(arena.alloc_rc(PhantomPinned));
/// ```
///
/// Multitude intentionally provides no `assume_init_pin` conversion for
/// `Pin<LocalRc<MaybeUninit<T>>>`. Initialize first; an address-sensitive value
/// still cannot then be pinned through an existing shared owner:
///
/// ```compile_fail
/// use core::marker::PhantomPinned;
/// use core::pin::Pin;
/// use multitude::{LocalArena, LocalRc};
///
/// let arena = LocalArena::new();
/// let value = arena.alloc_zeroed_rc::<PhantomPinned>();
/// // SAFETY: PhantomPinned is an inhabited zero-sized type.
/// let value: LocalRc<PhantomPinned> = unsafe { value.assume_init() };
/// let _: Pin<LocalRc<PhantomPinned>> = Pin::new(value);
/// ```
///
/// # Example
///
/// ```
/// use multitude::LocalArena;
///
/// let arena = LocalArena::new();
/// let a = arena.alloc_rc(42_u32);
/// let b = a.clone();
/// assert_eq!(*a, *b);
/// ```
pub struct LocalRc<
    T: ?Sized + SmartPointerPointee,
    A: Allocator + Clone = Global,
    M: HandleMetadata<T> = <T as SmartPointerPointee>::StoredMetadata,
> {
    /// Pointer to the first byte of the contained value. The strong count is
    /// stored before any allocation-resident slice/string metadata and is
    /// accessed with unaligned reads and writes.
    ptr: NonNull<u8>,
    /// Per-handle metadata. This is zero-sized for sized values, slices, and
    /// strings; trait-object handles carry their vtable here.
    metadata: M,
    /// Variance + dropck marker. `NonNull<u8>` + the raw-pointer phantom keep
    /// `LocalRc` `!Send`/`!Sync` automatically (no `unsafe impl` is added).
    _phantom: PhantomData<(*const T, A)>,
}

// Both the pointee and allocator may be observed through other owners after an
// unwind, so shared-reference unwind safety is required for both traits.
impl<
    T: ?Sized + SmartPointerPointee + core::panic::RefUnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::RefUnwindSafe,
> core::panic::RefUnwindSafe for LocalRc<T, A, M>
{
}
impl<
    T: ?Sized + SmartPointerPointee + core::panic::RefUnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::RefUnwindSafe,
> core::panic::UnwindSafe for LocalRc<T, A, M>
{
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> LocalRc<T, A> {
    /// Builds an `LocalRc` from a thin payload pointer.
    ///
    /// # Safety
    ///
    /// - `thin` must reference the payload of a fully-initialized `T` whose
    ///   storage was bump-allocated from a [`LocalChunk<A>`]
    ///   via the [`LocalStrong`](crate::internal::thin_dst::LocalStrong) allocator
    ///   path: a non-atomic `u32` strong count and any allocation-resident
    ///   metadata must already be initialized in the chunk prefix.
    ///   Handle-resident metadata must instead be supplied through
    ///   [`Self::from_raw_with_metadata`].
    /// - The caller must own one chunk reference for the returned `LocalRc`,
    ///   and the strong count must account for this handle. An
    ///   ownership-preserving conversion may transfer an existing reference
    ///   rather than acquire a new one.
    /// - `thin` must lie within the first `CHUNK_ALIGN` bytes of the chunk.
    pub(crate) unsafe fn from_raw(thin: LocalPayload<A>) -> Self {
        let thin = thin.into_raw();
        Self {
            ptr: thin,
            metadata: T::metadata_from_allocation(thin),
            _phantom: PhantomData,
        }
    }

    /// Builds an `LocalRc` with explicitly supplied pointer metadata.
    ///
    /// # Safety
    ///
    /// `thin` and `metadata` must describe the same initialized `T`, and the
    /// allocation must carry the strong-count and chunk references required by
    /// [`Self::from_raw`].
    pub(crate) unsafe fn from_raw_with_metadata(thin: LocalPayload<A>, metadata: T::Metadata) -> Self {
        let thin = thin.into_raw();
        Self {
            ptr: thin,
            metadata: T::store_metadata(metadata),
            _phantom: PhantomData,
        }
    }

    /// Returns the thin chunk pointer (see [`crate::LocalRc::thin_ptr`]).
    pub(crate) fn thin_ptr(&self) -> LocalPayload<A> {
        // SAFETY: `self` owns the required local chunk reference and keeps the
        // payload live while the tag is used for an ownership transfer.
        unsafe { LocalPayload::new(self.ptr) }
    }

    /// Pins a freshly-created owner before any ordinary alias can escape.
    ///
    /// # Safety
    ///
    /// No unpinned alias to this allocation may exist or be created.
    pub(crate) unsafe fn pin_fresh(this: Self) -> Pin<Self> {
        // SAFETY: the caller guarantees that no unpinned alias exists or can
        // be created. `LocalRc::get_mut` can expose the pointee only through an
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
    /// use multitude::{LocalArena, LocalRc};
    ///
    /// let arena = LocalArena::new();
    /// let mut value = arena.alloc_rc(1_u32);
    /// *LocalRc::get_mut(&mut value).expect("the owner is unique") = 2;
    /// assert_eq!(*value, 2);
    /// ```
    #[inline]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        let value_align = mem::align_of_val::<T>(&**this);
        // SAFETY: `this` keeps the unaligned strong-count prefix alive.
        let strong = unsafe { thin_dst::local_strong_ptr::<T>(this.ptr, value_align) };
        // SAFETY: `LocalRc` is single-threaded and the count slot is live.
        if unsafe { ptr::read_unaligned(strong) } != 1 {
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
    /// use multitude::{LocalArena, LocalRc};
    ///
    /// let arena = LocalArena::new();
    /// let first = arena.alloc_rc(7_u32);
    /// let clone = first.clone();
    /// let other = arena.alloc_rc(7_u32);
    /// assert!(LocalRc::ptr_eq(&first, &clone));
    /// assert!(!LocalRc::ptr_eq(&first, &other));
    /// ```
    #[inline]
    #[must_use]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        ptr::addr_eq(a.ptr.as_ptr(), b.ptr.as_ptr())
    }

    /// Returns the number of handles sharing this allocation.
    #[must_use]
    pub fn strong_count(this: &Self) -> usize {
        let value_align = mem::align_of_val::<T>(&**this);
        // SAFETY: the handle keeps the unaligned local strong-count slot alive.
        let strong = unsafe { thin_dst::local_strong_ptr::<T>(this.ptr, value_align) };
        // SAFETY: `LocalRc` is confined to one thread and the slot is accessed
        // unaligned for its potentially packed prefix.
        unsafe { ptr::read_unaligned(strong) as usize }
    }
}

impl_thin_smart_ptr_common!(LocalRc);

impl<T, A: Allocator + Clone> LocalRc<T, A> {
    /// Converts this owner into a trait-object owner in place.
    ///
    /// The value is neither moved nor reallocated. See [`coerce!`](crate::coerce!)
    /// for the supported trait-object targets.
    ///
    /// Existing sized and erased clones continue sharing the same strong
    /// count. Each erased clone carries its own trait-object vtable.
    #[must_use]
    pub fn unsize<U, F>(this: Self, coercion: Coercion<T, U, F>) -> LocalRc<U, A>
    where
        U: ?Sized + SmartPointerPointee + ptr_meta::Pointee<Metadata = ptr_meta::DynMetadata<U>>,
        F: FnOnce(*const T) -> *const U,
    {
        let metadata = crate::coerce::unsize_metadata(this.ptr, coercion);
        let payload = this.thin_ptr();
        mem::forget(this);
        // SAFETY: the coercion produced the vtable for the initialized value at
        // `payload`; the consumed handle's strong and chunk references transfer to
        // the returned handle.
        unsafe { LocalRc::from_raw_with_metadata(payload, metadata) }
    }

    /// Converts this pinned owner into a pinned trait-object owner.
    ///
    /// The value is neither moved nor exposed. See [`coerce!`](crate::coerce!)
    /// for the supported trait-object targets.
    #[must_use]
    pub fn unsize_pin<U, F>(this: Pin<Self>, coercion: Coercion<T, U, F>) -> Pin<LocalRc<U, A>>
    where
        U: ?Sized + SmartPointerPointee + ptr_meta::Pointee<Metadata = ptr_meta::DynMetadata<U>>,
        F: FnOnce(*const T) -> *const U,
    {
        // SAFETY: the ordinary owner exists only inside this method. `unsize`
        // changes pointer metadata without moving the allocation, and the
        // resulting owner is re-pinned before it can escape.
        unsafe {
            let this = Pin::into_inner_unchecked(this);
            LocalRc::pin_fresh(Self::unsize(this, coercion))
        }
    }
}

impl<T, A: Allocator + Clone> LocalRc<MaybeUninit<T>, A> {
    /// Convert an initialized `MaybeUninit<T>` handle into a `T` handle.
    ///
    /// This is O(1) — no copy or allocation.
    ///
    /// # Safety
    ///
    /// The `MaybeUninit<T>` must contain a fully-initialized, valid `T`.
    ///
    /// This conversion leaves other handles unchanged. To destroy `T`, a
    /// converted `LocalRc<T>` must be the last handle to drop. If an
    /// unconverted `LocalRc<MaybeUninit<T>>` drops last, the value is not
    /// destroyed.
    ///
    /// ```
    /// use multitude::{LocalArena, LocalRc};
    ///
    /// let arena = LocalArena::new();
    /// let value = arena.alloc_zeroed_rc::<u32>();
    /// // SAFETY: zero is a valid `u32` representation.
    /// let value: LocalRc<u32> = unsafe { value.assume_init() };
    /// assert_eq!(*value, 0);
    /// ```
    #[inline]
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalRc<T, A> {
        let thin = self.thin_ptr();
        mem::forget(self);
        // SAFETY: the caller guarantees the `MaybeUninit<T>` holds an
        // initialized, valid `T`. `MaybeUninit<T>` and `T` share the same
        // strong-prefix chunk layout, so the thin pointer (whose chunk `+1` is
        // transferred via `mem::forget(self)`) reconstructs a valid `LocalRc<T>`.
        unsafe { LocalRc::from_raw(thin) }
    }
}

impl<T, A: Allocator + Clone> LocalRc<[MaybeUninit<T>], A> {
    /// Convert an initialized `LocalRc<[MaybeUninit<T>]>` into an `LocalRc<[T]>`. O(1).
    ///
    /// # Safety
    ///
    /// Every element of the slice must contain a fully-initialized, valid `T`.
    ///
    /// This conversion leaves other handles unchanged. To destroy the
    /// elements, a converted `LocalRc<[T]>` must be the last handle to drop.
    /// If an unconverted `LocalRc<[MaybeUninit<T>]>` drops last, the elements
    /// are not destroyed.
    ///
    /// ```
    /// use multitude::{LocalArena, LocalRc};
    ///
    /// let arena = LocalArena::new();
    /// let values = arena.alloc_zeroed_slice_rc::<u16>(3);
    /// // SAFETY: zero is a valid `u16` representation.
    /// let values: LocalRc<[u16]> = unsafe { values.assume_init() };
    /// assert_eq!(&*values, &[0, 0, 0]);
    /// ```
    #[inline]
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalRc<[T], A> {
        let thin = self.thin_ptr();
        mem::forget(self);
        // SAFETY: the caller guarantees every element is an initialized, valid
        // `T`. `[MaybeUninit<T>]` and `[T]` share the same strong-prefix chunk
        // layout and length metadata, so the thin pointer (whose chunk `+1` is
        // transferred via `mem::forget(self)`) reconstructs a valid `LocalRc<[T]>`.
        unsafe { LocalRc::from_raw(thin) }
    }
}

/// Aborts after the strong count would cross Multitude's saturation threshold.
#[cfg_attr(coverage_nightly, coverage(off))]
#[inline(never)]
#[cold]
fn strong_overflow_abort() -> ! {
    refcount_overflow_abort()
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone, M: HandleMetadata<T>> Clone for LocalRc<T, A, M> {
    fn clone(&self) -> Self {
        let value_align = mem::align_of_val::<T>(&**self);
        // SAFETY: `self` keeps the value (and its strong-count prefix) alive, so
        // the unaligned count slot is live and within the chunk's provenance.
        let strong = unsafe { thin_dst::local_strong_ptr::<T>(self.ptr, value_align) };
        // SAFETY: non-atomic, single-thread; the slot may be unaligned, so use
        // unaligned load/store. `LocalRc` is `!Send`/`!Sync`, so no other thread can
        // race this read-modify-write.
        unsafe {
            let next = ptr::read_unaligned(strong).wrapping_add(1);
            if next == 0 || next > MAX_STRONG_REFCOUNT {
                strong_overflow_abort();
            }
            ptr::write_unaligned(strong, next);
        }
        Self {
            ptr: self.ptr,
            metadata: self.metadata,
            _phantom: PhantomData,
        }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone, M: HandleMetadata<T>> Drop for LocalRc<T, A, M> {
    fn drop(&mut self) {
        let value_align = mem::align_of_val::<T>(&**self);
        // SAFETY: the value (and its strong-count prefix) is still live while
        // this handle exists; the unaligned count slot is within chunk
        // provenance.
        let strong = unsafe { thin_dst::local_strong_ptr::<T>(self.ptr, value_align) };
        // Decrement unconditionally and detect the last reference by the zero
        // result, mirroring `Arc`'s single fused `dec`. This lets the backend
        // fold the unaligned load/sub/store into one memory decrement instead
        // of a read + compare that leaves an extra instruction on the
        // last-drop path. Writing `0` on the final drop is harmless: the slot
        // is reclaimed immediately below and never read again.
        // SAFETY: non-atomic, single-thread unaligned read-modify-write.
        let previous = unsafe { ptr::read_unaligned(strong) };
        debug_assert!(previous != 0, "a live LocalRc handle must have a nonzero strong count");
        let next = previous - 1;
        // SAFETY: same slot; the count stays valid (positive until the final
        // drop, then `0`).
        unsafe { ptr::write_unaligned(strong, next) };
        if next != 0 {
            return;
        }

        // Last strong reference. No fence is needed (single-thread). Adopt the
        // chunk's +1 *before* `T::drop` so a panicking destructor still releases
        // the chunk via `ChunkRef`'s `Drop`.
        //
        // SAFETY: `ptr` is hosted in a CHUNK_ALIGN-aligned `LocalChunk` holding
        // exactly one outstanding +1 for this allocation; `from_value_ptr`
        // adopts it.
        // The value is a valid `T` and is dropped exactly once (on the strong →
        // 0 transition).
        unsafe {
            let _chunk: ChunkRef<A, LocalChunk<A>> = ChunkRef::from_value_ptr(self.ptr);
            let fat = self.as_fat_ptr();
            ptr::drop_in_place(fat.as_ptr());
        }
    }
}

#[cfg(any(test, feature = "serde"))]
impl<T, A, M> Serialize for LocalRc<T, A, M>
where
    T: ?Sized + SmartPointerPointee + Serialize,
    A: Allocator + Clone,
    M: HandleMetadata<T>,
{
    #[inline]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

// The non-atomic strong count makes `LocalRc` intentionally `!Send` and `!Sync`.

impl<'a, T, A: Allocator + Clone> From<LocalVec<'a, T, A>> for LocalRc<[T], A> {
    /// Freezes the vector into a fixed-length reference-counted slice.
    ///
    /// Generally **O(1)** (reuses the existing storage with no copy), except in
    /// rare edge cases where it falls back to an **O(n)** element move.
    #[inline]
    fn from(v: LocalVec<'a, T, A>) -> Self {
        v.into_rc_slice()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalArena;

    #[test]
    fn clone_below_max_refcount_threshold_does_not_abort() {
        let arena = LocalArena::new();
        let rc = arena.alloc_rc(0xABCD_u32);
        // SAFETY: `rc` keeps the value and its strong-count prefix live.
        let strong = unsafe { thin_dst::local_strong_ptr::<u32>(rc.thin_ptr().into_raw(), mem::align_of::<u32>()) };
        // SAFETY: unaligned, single-thread access.
        unsafe { ptr::write_unaligned(strong, MAX_STRONG_REFCOUNT - 1) };
        #[expect(clippy::redundant_clone, reason = "exercising the overflow guard at the threshold is the point")]
        let clone = rc.clone();
        assert_eq!(*clone, 0xABCD);
        // Restore the true live-handle count so the two drops tear down cleanly.
        // SAFETY: `strong` points at `rc`'s live, single-thread strong-count
        // prefix; the unaligned write restores the true live-handle count (2).
        unsafe { ptr::write_unaligned(strong, 2) };
    }

    #[test]
    fn clone_at_max_refcount_threshold_preserves_count() {
        let arena = LocalArena::new();
        let rc = arena.alloc_rc(0xABCD_u32);
        // SAFETY: `rc` keeps the value and its strong-count prefix live.
        let strong = unsafe { thin_dst::local_strong_ptr::<u32>(rc.thin_ptr().into_raw(), mem::align_of::<u32>()) };
        // SAFETY: unaligned, single-thread access.
        unsafe { ptr::write_unaligned(strong, MAX_STRONG_REFCOUNT) };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _clone = rc.clone();
        }));
        let _panic = result.expect_err("clone at the threshold must panic");
        // SAFETY: unaligned, single-thread access while `rc` keeps the prefix live.
        assert_eq!(unsafe { ptr::read_unaligned(strong) }, MAX_STRONG_REFCOUNT);
        // SAFETY: restore the real live-handle count before teardown.
        unsafe { ptr::write_unaligned(strong, 1) };
    }

    #[test]
    fn clone_at_u32_max_preserves_count() {
        let arena = LocalArena::new();
        let rc = arena.alloc_rc(0xABCD_u32);
        // SAFETY: `rc` keeps the value and its strong-count prefix live.
        let strong = unsafe { thin_dst::local_strong_ptr::<u32>(rc.thin_ptr().into_raw(), mem::align_of::<u32>()) };
        // SAFETY: unaligned, single-thread access.
        unsafe { ptr::write_unaligned(strong, u32::MAX) };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _clone = rc.clone();
        }));
        let _panic = result.expect_err("clone at u32::MAX must panic");
        // SAFETY: unaligned, single-thread access while `rc` keeps the prefix live.
        assert_eq!(unsafe { ptr::read_unaligned(strong) }, u32::MAX);
        // SAFETY: restore the real live-handle count before teardown.
        unsafe { ptr::write_unaligned(strong, 1) };
    }
}
