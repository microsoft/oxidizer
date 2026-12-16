// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::marker::PhantomData;
use core::mem;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::internal::arena_buf::ArenaBuf;
use crate::internal::constants::buffer_freezable;
use crate::internal::thin_dst::LocalStrong;
use crate::local_arena::alloc_prefixed::worst_case_strong_slice_payload;
use crate::{AllocError, LocalArena};

/// Stores a growable element range in local-arena-backed storage.
///
/// The arena-backed buffer owns the initialized elements. The arena reference
/// keeps its storage live and supplies growth and tail-reclamation operations.
/// Its standard vector operations behave like those on [`std::vec::Vec`].
///
/// By-value ownership is not [`UnwindSafe`](core::panic::UnwindSafe) because
/// the storage representation carries an exclusive-borrow marker. Shared
/// references are [`RefUnwindSafe`](core::panic::RefUnwindSafe) when `T` and the
/// allocator representation provide that guarantee.
///
/// # Examples
///
/// ```
/// use multitude::LocalArena;
///
/// let arena = LocalArena::new();
/// let mut values = arena.alloc_vec();
/// values.extend([1, 2, 3]);
/// let frozen = values.into_boxed_slice();
/// assert_eq!(&*frozen, &[1, 2, 3]);
/// ```
pub struct LocalVec<'a, T, A: Allocator + Clone = Global> {
    pub(super) buf: ArenaBuf<'a, T>,
    pub(super) arena: &'a LocalArena<A>,
    /// Preserves covariance in `T` and independently enforces `!Send`/`!Sync`.
    pub(super) _phantom: PhantomData<*const T>,
}

impl<'a, T, A: Allocator + Clone> LocalVec<'a, T, A> {
    /// Constructs an empty vector associated with `arena`.
    #[inline]
    pub(super) const fn from_empty(arena: &'a LocalArena<A>) -> Self {
        Self {
            buf: ArenaBuf::new(),
            arena,
            _phantom: PhantomData,
        }
    }

    /// Constructs a tail that was split from this vector's own buffer.
    #[inline]
    pub(super) fn split_off_buffer(&mut self, at: usize) -> Self {
        let buf = self.buf.split_off_buf(at);
        Self {
            buf,
            arena: self.arena,
            _phantom: PhantomData,
        }
    }

    /// Returns the arena this `LocalVec` borrows from.
    #[inline]
    pub(crate) const fn arena(&self) -> &'a LocalArena<A> {
        self.arena
    }

    /// Grows the backing buffer to at least `new_cap` elements.
    ///
    /// This is a no-op for zero-sized elements. For all other element types,
    /// callers must pass a capacity greater than the current capacity.
    #[cold]
    #[inline(never)]
    pub(super) fn try_grow_to(&mut self, new_cap: usize) -> Result<(), AllocError> {
        if const { mem::size_of::<T>() == 0 } {
            return Ok(());
        }
        debug_assert!(new_cap > self.buf.cap(), "try_grow_to: callers must ensure new_cap > current cap");

        let payload_bytes = mem::size_of::<T>().checked_mul(new_cap).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        // #[gamma::skip(cond.always_true, reason = "Using the freezable reservation layout for a non-freezable element adds only unused prefix bytes; the logical buffer retains the requested payload and normal vector behavior")]
        let refill_hint = if const { buffer_freezable::<T>() } {
            worst_case_strong_slice_payload::<LocalStrong, T>(new_cap)
        } else {
            payload_bytes
                .checked_add(mem::align_of::<T>())
                .ok_or(AllocError::CAPACITY_OVERFLOW)?
        };
        let old_cap = self.buf.cap();

        if
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, reason = "An empty non-ZST buffer uses the dangling element-alignment address below CHUNK_ALIGN, while every live chunk cursor is at or above its nonnull CHUNK_ALIGN-aligned base; the extra in-place-growth attempt therefore returns false without mutation")]
        old_cap > 0 {
            let elem = mem::size_of::<T>();
            let base = self.buf.as_ptr() as usize;
            if let (Some(old_bytes), Some(new_bytes)) = (old_cap.checked_mul(elem), new_cap.checked_mul(elem))
                && self.arena.try_grow_local_in_place(base, old_bytes, new_bytes)
            {
                // SAFETY: the bump cursor was advanced to cover `new_cap`
                // contiguous elements at the same base pointer, so capacity
                // can increase without moving an element.
                unsafe { self.buf.set_cap(new_cap) };
                return Ok(());
            }
        }

        let reserved = loop {
            // #[gamma::skip(cond.always_true, reason = "Reserving through the freezable path for a non-freezable element adds only internal prefix bytes; the returned element slice retains the same capacity and does not expose the prefix")]
            let reserved = if const { buffer_freezable::<T>() } {
                self.arena.try_reserve_freezable_slice::<T>(new_cap)
            } else {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Normal and oversized chunk allocation rounds this request into the same usable capacity, so either adjacent request still returns enough contiguous slots for the public operation")]
                self.arena.try_reserve_local_slice::<T>(new_cap)
            };
            if let Some(reserved) = reserved {
                break reserved;
            }
            if self.arena.is_oversized(refill_hint) {
                return self.grow_into_oversized_buffer(new_cap, refill_hint, old_cap);
            }
            self.arena.refill(refill_hint)?;
        };

        #[cfg(any(test, feature = "stats"))]
        if old_cap > 0 {
            self.arena.record_relocation();
        }
        self.buf.replace_buffer(reserved);
        Ok(())
    }

    /// Relocates the buffer to a dedicated chunk for an oversized request.
    #[cold]
    fn grow_into_oversized_buffer(&mut self, new_cap: usize, refill_hint: usize, old_cap: usize) -> Result<(), AllocError> {
        // #[gamma::skip(expr.decrement, reason = "The provider rounds oversized reservations and adds alignment allowance, so one byte less still fits this request")]
        let (new_ptr, new_cap_actual) = self.arena.alloc_oversized_local_with(refill_hint, |mutator| {
            // #[gamma::skip(cond.always_false, reason = "Using the ordinary uninitialized slice for a freezable element omits zero-copy freezing metadata, but freeze operations preserve their public behavior through the documented relocation fallback")]
            let ticket = if const { buffer_freezable::<T>() } {
                mutator.try_alloc_freezable_slice::<T>(new_cap)
            } else {
                // #[gamma::skip(expr.decrement, reason = "Dedicated-chunk alignment rounds this adjacent request to the same usable element capacity")]
                mutator.try_alloc_uninit_slice::<T>(new_cap)
            };
            ticket
                .expect("dedicated oversized chunk sized to fit growable buffer")
                .into_raw_buffer()
        })?;
        #[cfg(any(test, feature = "stats"))]
        if old_cap > 0 {
            self.arena.record_relocation();
        }
        #[cfg(not(any(test, feature = "stats")))]
        let _ = old_cap;
        // SAFETY: the arena retains the chunk for `'a`, the reservation is
        // fresh and does not overlap the old buffer, and its `LocalStrong`
        // freeze prefix matches this local-family `LocalVec`.
        unsafe { self.buf.replace_buffer_raw(new_ptr, new_cap_actual) };
        // The old chunk remains in the arena until reset or teardown because a
        // zero-copy split sibling can still own a disjoint range in it.
        Ok(())
    }
}

impl<'a, T, A: Allocator + Clone, const N: usize> LocalVec<'a, [T; N], A> {
    /// Transfers an array-element buffer into its flattened element view.
    pub(super) fn into_flattened_storage(self) -> LocalVec<'a, T, A> {
        let arena = self.arena;
        let mut vec = mem::ManuallyDrop::new(self);
        let len = vec.buf.len();
        let cap = vec.buf.cap();
        let ptr = vec.buf.as_mut_ptr().cast::<T>();
        let freeze_prefix = vec.buf.has_freeze_prefix();
        let new_len = len.checked_mul(N).expect("LocalVec::into_flattened: length overflow");
        let new_cap = if mem::size_of::<T>() == 0 {
            usize::MAX
        } else {
            cap.checked_mul(N).expect("LocalVec::into_flattened: capacity overflow")
        };
        // SAFETY: arrays and their contiguous elements have the same base and
        // alignment. The buffer contains `len * N` initialized `T`s in the
        // same arena chunk, and `ManuallyDrop` transfers their ownership to the
        // returned vector without dropping them here.
        let buf = unsafe { ArenaBuf::from_raw_parts(NonNull::new_unchecked(ptr), new_len, new_cap, freeze_prefix) };
        LocalVec {
            buf,
            arena,
            _phantom: PhantomData,
        }
    }
}

impl<T, A: Allocator + Clone> Drop for LocalVec<'_, T, A> {
    #[inline]
    // #[gamma::skip(fn_value.unit, reason = "ArenaBuf's field destructor still drops all elements, while tail reclamation is an optional arena-space optimization")]
    fn drop(&mut self) {
        // Drop elements before reclaiming storage so reentrant allocations
        // cannot overwrite elements still being dropped. Reclaim succeeds only
        // while this buffer remains at the current chunk's cursor.
        // #[gamma::skip(stmt.delete_call, literal.int_increment, reason = "ArenaBuf's field destructor drops any elements left by this call, while retaining an otherwise reclaimable tail is not observable")]
        self.buf.truncate(0);
        // #[gamma::skip(literal.int_increment, reason = "A destructor cannot use this vector's freed tail; retaining one nominal capacity slot is not observable after the owner is destroyed")]
        let _ = self.reclaim_capacity_tail(0);
    }
}

#[cfg(test)]
mod tests {
    use super::LocalVec;
    use crate::LocalArena;

    #[test]
    fn zero_sized_growth_does_not_require_backing_storage() {
        let arena = LocalArena::new();
        let mut values: LocalVec<()> = LocalVec::from_empty(&arena);

        values.try_grow_to(1).unwrap();

        assert_eq!(values.capacity(), usize::MAX);
        assert_eq!(arena.stats().total_bytes_allocated, 0);
    }
}
