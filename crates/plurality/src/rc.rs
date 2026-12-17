// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `local_rc.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "pointer-recovery and slot-lifecycle paths group tightly-coupled unsafe operations under a single documented safety invariant; one block per operation would duplicate that invariant and obscure it"
)]

use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::Deref;
use core::pin::Pin;
use core::ptr::{NonNull, addr_eq};

use allocator_api2::alloc::{Allocator, Global};

use crate::atomic::AtomicU32;
use crate::common::impl_handle_common_unsized;
use crate::pool::{AtomicCore, ErasedSlot, drop_and_free_val, refcount_ptr};
use crate::slot::{SlotCell, check_refcount_overflow};
use crate::{Coercion, coerce};

/// A shared, **non-atomically** reference-counted handle to a value in a [`Pool`](crate::Pool) or [`MultiPool`](crate::MultiPool).
///
/// `Rc` is `Arc` without the atomic refcount: cloning and dropping use plain
/// integer increments/decrements instead of locked atomics, which is cheaper for
/// clone/drop-heavy single-threaded sharing (shared-subtree ASTs, DAGs). The
/// cost is that `Rc` is `!Send + !Sync` — it can never leave its thread.
///
/// Derefs to `&T` (read-only); the value is dropped and the slot returned when
/// the last `Rc` drops. `Rc` may outlive the `Pool` handle. Like [`Box`](crate::Box),
/// it is generic over `T: ?Sized` and can share an unsized value via [`Rc::unsize`].
///
/// Pinning follows [`alloc::rc::Rc::pin`]'s construction-time model. Use
/// [`Pool::alloc_rc_pin`](crate::Pool::alloc_rc_pin) for `!Unpin` values.
/// [`Pin::new`] can wrap an existing owner only when `T: Unpin`; Plurality
/// provides no safe conversion for an existing owner of a `!Unpin` value after
/// an ordinary alias may have escaped.
pub struct Rc<T: ?Sized, A: Allocator = Global> {
    /// Offset-zero payload address of the originating live occupied slot.
    ///
    /// The slot contains an initialized `AtomicU32` reference count at the
    /// geometry-defined offset. Unsizing can change pointer metadata, but it
    /// preserves this address and therefore the originating slot.
    slot: ErasedSlot<T, AtomicCore>,
    _marker: PhantomData<A>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

// Both the pointee and allocator may be observed through other owners after an
// unwind, so shared-reference unwind safety is required for both traits.
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Rc<T, A> {}
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Rc<T, A> {}

// The `alloc::rc::Rc` marker makes `Rc` unconditionally `!Send + !Sync`, which
// permits non-atomic refcount access while occupied. The same field is atomic
// storage because free slots use it as a cross-thread free-list link.
// Loom lacks `AtomicU32::as_ptr`, so model builds use instrumented relaxed
// operations; single-threaded access gives them the same semantics here.

#[cfg(not(loom))]
#[inline]
unsafe fn inc_count(refcount: *mut AtomicU32) -> u32 {
    // SAFETY: exclusive single-thread access to an occupied slot's refcount.
    unsafe {
        let p = (*refcount).as_ptr();
        let old = *p;
        *p = old.wrapping_add(1);
        old
    }
}

#[cfg(test)]
#[cfg(not(loom))]
#[test]
fn private_rc_increment_returns_exact_previous_count() {
    for old in [1, 7, (u32::MAX / 2) - 1] {
        let mut count = AtomicU32::new(old);
        // SAFETY: this local counter has exclusive single-thread access.
        assert_eq!(unsafe { inc_count(&raw mut count) }, old);
        assert_eq!(count.load(crate::atomic::Ordering::Relaxed), old + 1);
    }
}

#[cfg(loom)]
#[inline]
unsafe fn inc_count(refcount: *mut AtomicU32) -> u32 {
    use crate::atomic::Ordering::Relaxed;
    // SAFETY: occupied slot; single-thread access.
    unsafe { (*refcount).fetch_add(1, Relaxed) }
}

#[cfg(not(loom))]
#[inline]
unsafe fn dec_count(refcount: *mut AtomicU32) -> u32 {
    // SAFETY: exclusive single-thread access to an occupied slot's refcount.
    unsafe {
        let p = (*refcount).as_ptr();
        let old = *p;
        *p = old.wrapping_sub(1);
        old
    }
}

#[cfg(loom)]
#[inline]
unsafe fn dec_count(refcount: *mut AtomicU32) -> u32 {
    use crate::atomic::Ordering::Relaxed;
    // SAFETY: occupied slot; single-thread access.
    unsafe { (*refcount).fetch_sub(1, Relaxed) }
}

#[cfg(not(loom))]
#[inline]
unsafe fn read_count(refcount: *mut AtomicU32) -> u32 {
    // SAFETY: exclusive single-thread access to an occupied slot's refcount.
    unsafe { *(*refcount).as_ptr() }
}

#[cfg(loom)]
#[inline]
unsafe fn read_count(refcount: *mut AtomicU32) -> u32 {
    use crate::atomic::Ordering::Relaxed;
    // SAFETY: occupied slot; single-thread access.
    unsafe { (*refcount).load(Relaxed) }
}

impl<T, A: Allocator> Rc<T, A> {
    #[inline]
    /// Constructs a shared claim from an occupied slot with count one.
    ///
    /// # Safety
    /// The slot must be live and initialized, its count must be one, and its
    /// detached pool claim must transfer exactly once with allocator type `A`.
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T, AtomicU32>>) -> Self {
        Self {
            // The value is field 0 of `SlotCell<T>`, so its address is the slot address.
            // SAFETY: `from_slot` transfers the pool's initial non-atomic slot
            // count claim to this shared owner exactly once.
            slot: unsafe { ErasedSlot::from_value(slot.cast::<T>()) },
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Erases a sized `Rc<T>` into an `Rc<U>` for an unsized `U` (e.g. a trait
    /// object or slice), transferring this handle's share of the slot.
    ///
    /// Like [`Box::unsize`](crate::Box::unsize), the
    /// [`Coercion`] token proves
    /// that the conversion preserves the slot's address and provenance:
    ///
    /// ```
    /// use core::fmt::Debug;
    ///
    /// use plurality::{Pool, Rc, coerce};
    ///
    /// let pool = Pool::<u32>::new();
    /// let r = pool.alloc_rc(7u32);
    /// let dyn_r: Rc<dyn Debug> = Rc::unsize::<dyn Debug>(r, coerce!(dyn Debug));
    /// assert_eq!(format!("{dyn_r:?}"), "7");
    /// ```
    ///
    /// The refcount is unchanged — other clones (which may still be `Rc<T>`) keep
    /// sharing the same slot; whichever handle drops last frees it.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> Rc<U, A> {
        let value = coerce::unsize(this.slot.as_non_null(), coercion);
        // The returned handle inherits this handle's share of the slot.
        forget(this);
        // SAFETY: coercion preserves the field invariant's payload address,
        // and `forget` transfers this handle's one slot and pool claim. The
        // resulting handle preserves this handle's `A`.
        unsafe { Rc::from_value(value) }
    }

    /// Erases a pinned sized owner while preserving its pinning guarantee.
    ///
    /// The allocation stays fixed and no ordinary owner is exposed. Erasing an
    /// `Unpin` target can produce an unsized target, such as a trait object,
    /// that no longer promises `Unpin`. The result must therefore satisfy the
    /// pinning drop guarantee even if `Pin::new` wrapped the input.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    #[must_use]
    pub fn unsize_pin<U: ?Sized>(this: Pin<Self>, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> Pin<Rc<U, A>>
    where
        A: 'static,
    {
        // SAFETY: `this` is already pinned, and `unsize` changes only pointer
        // metadata without moving or exposing the value. If the owner is
        // forgotten, its outstanding pool claim retains `PoolInner`, the
        // stored allocator (or `MultiPool` layout clone), and the chunk,
        // preventing teardown. The `Allocator` contract guarantees the
        // still-allocated chunk remains valid. `A: 'static` separately excludes
        // allocator types with shorter-lived borrows.
        unsafe {
            let owner = Pin::into_inner_unchecked(this);
            let erased = Self::unsize(owner, coercion);
            Pin::new_unchecked(erased)
        }
    }
}

impl<T: ?Sized, A: Allocator> Rc<T, A> {
    /// Constructs an `Rc` claim from an occupied value pointer.
    ///
    /// # Safety
    /// `value` must satisfy the `slot` field invariant and one live slot count
    /// claim from the non-atomic counter must transfer or be newly established
    /// for the returned handle. `A` must be the allocator type used by the
    /// originating pool, including any lifetime carried by that type; a
    /// different `A` could falsely grant cross-thread teardown or extend the
    /// allocator lifetime. The corresponding detached pool claim must remain
    /// outstanding.
    #[inline]
    unsafe fn from_value(value: NonNull<T>) -> Self {
        Self {
            // SAFETY: the caller transfers a payload and a local slot claim
            // from a pool that uses `AtomicCore`.
            slot: unsafe { ErasedSlot::from_value(value) },
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Pins a newly constructed owner representation before it can escape.
    ///
    /// # Safety
    /// No ordinary, unpinned alias to this allocation may exist. Existing
    /// aliases, if any, must already be pinned owners.
    #[inline]
    pub(crate) unsafe fn into_pin_fresh(this: Self) -> Pin<Self>
    where
        A: 'static,
    {
        // SAFETY: the caller guarantees that no ordinary alias exists, and the
        // owner retains the occupied slot at a stable address. If the owner is
        // forgotten, its outstanding pool claim retains `PoolInner`, the
        // stored allocator (or `MultiPool` layout clone), and the chunk,
        // preventing teardown. The `Allocator` contract guarantees the
        // still-allocated chunk remains valid. `A: 'static` separately excludes
        // allocator types with shorter-lived borrows.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Returns a mutable reference to the value if this `Rc` is the only handle
    /// to its slot, otherwise `None`. Mirrors [`alloc::rc::Rc::get_mut`].
    #[must_use]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        // SAFETY: the field invariant recovers the initialized counter of this
        // live occupied slot. `Rc` is single-threaded.
        let unique = unsafe { read_count(refcount_ptr(this.slot)) == 1 };
        // SAFETY: a unique handle, so `&mut` to the slot value is exclusive.
        unique.then(|| unsafe { this.slot.as_mut() })
    }

    /// Returns `true` if both handles point to the same slot (the same
    /// allocation). Mirrors [`alloc::rc::Rc::ptr_eq`].
    #[must_use]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        addr_eq(a.slot.as_ptr(), b.slot.as_ptr())
    }
}

impl<T, A: Allocator> Rc<MaybeUninit<T>, A> {
    #[inline]
    /// Writes `value` into a uniquely owned uninitialized slot.
    ///
    /// # Safety
    ///
    /// The reference count must be one, and no clone or type-erased handle to
    /// this allocation may exist.
    pub(crate) unsafe fn write_value(&mut self, value: T) {
        // SAFETY: the caller guarantees sole ownership for exclusive access.
        unsafe { self.slot.as_mut().write(value) };
    }

    /// Converts an uninitialized rc into an initialized one.
    ///
    /// # Safety
    /// The value must have been fully initialized before calling. If other `Rc`
    /// clones to this slot exist, they must observe an initialized value.
    #[must_use]
    pub unsafe fn assume_init(self) -> Rc<T, A> {
        let value = self.slot.as_non_null().cast::<T>();
        // Don't run the uninit handle's destructor; transfer the slot as-is.
        forget(self);
        // SAFETY: the caller initialized the value and `forget` transfers this
        // handle's one slot and detached pool claim at the same address.
        unsafe { Rc::from_value(value) }
    }
}

impl<T: ?Sized, A: Allocator> Clone for Rc<T, A> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: the field invariant recovers the initialized counter of this
        // live occupied slot. `Rc` is `!Send + !Sync`, so the selected
        // single-thread increment is sound.
        let old = unsafe { inc_count(refcount_ptr(self.slot)) };
        check_refcount_overflow(old);
        // SAFETY: the increment established the additional slot claim
        // represented by this clone.
        unsafe { Self::from_value(self.slot.as_non_null()) }
    }
}

impl<T: ?Sized, A: Allocator> Deref for Rc<T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: this handle keeps the slot live and initialized for the
        // borrow. Shared-handle API rules exclude a conflicting exclusive
        // reference while this `&self` borrow exists.
        unsafe { self.slot.as_ref() }
    }
}

impl<T: ?Sized, A: Allocator> Drop for Rc<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the field invariant recovers the initialized counter of this
        // live occupied slot. `Rc` confines access to one thread, so the
        // selected decrement is sound.
        let prev = unsafe { dec_count(refcount_ptr(self.slot)) };
        if prev != 1 {
            return;
        }
        // SAFETY: last reference — drop the value once, then return the slot.
        // `free_slot` publishes the link with an atomic `Release`, so the next
        // (atomic) reader sees a coherent slot.
        unsafe { drop_and_free_val(self.slot) };
    }
}

impl_handle_common_unsized!(Rc);

#[cfg(all(test, not(loom)))]
#[test]
fn rc_clone_checks_the_actual_increment_result_at_the_overflow_boundary() {
    use crate::atomic::Ordering::Relaxed;

    let pool = crate::Pool::<u32>::new();
    let value = pool.alloc_rc(17);
    // SAFETY: this test is the sole owner and restores the artificial count
    // before the initialized slot's ordinary destructor can run.
    let count = unsafe { &*refcount_ptr(value.slot) };
    count.store(i32::MAX as u32, Relaxed);
    let requested = crate::test_hooks::abort_was_requested(|| drop(value.clone()));
    count.store(1, Relaxed);
    assert!(requested);
    assert_eq!(*value, 17);
}

/// Preserves the allocator lifetime requirement for pinned unsized `Rc` owners.
///
/// ```compile_fail
/// use core::fmt::Debug;
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::{Pool, Rc, coerce};
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// // `Pin::new` accepts the `Unpin` target without applying the allocator
/// // lifetime requirement; `unsize_pin` is the failure under test.
/// let pinned = Pin::new(pool.alloc_rc(1));
/// let _: Pin<Rc<dyn Debug, _>> = Rc::unsize_pin(pinned, coerce!(dyn Debug));
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct RcPinRequiresStaticAllocator;
