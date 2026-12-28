// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! LocalArena-level reservation and lifetime promotion.
//!
//! Local reservations remain valid because their chunks are retained until an
//! exclusive reset or drop. Smart-pointer reservations acquire independent
//! chunk ownership before the arena borrow ends.

use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::LocalArena;
use crate::internal::chunk_mutator::ChunkMutator;
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::local_chunk::LocalChunk;
use crate::internal::thin_dst::{LocalPayload, LocalStrong};
use crate::internal::uninit::Uninit;
use crate::local_arena::alloc_value::acquire_chunk_ref_from_mutator;

/// Keeps a smart-pointer reservation and its chunk ownership together.
///
/// This wrapper prevents initialization from being invoked after its ticket
/// loses the reference that keeps the hosting chunk alive. The guard releases
/// the reference on unwind and transfers it to the smart pointer on success.
pub(in crate::local_arena) struct SmartReservation<R, A: Allocator + Clone> {
    ticket: R,
    chunk_ref: ChunkRef<A, LocalChunk<A>>,
}

impl<R, A: Allocator + Clone> SmartReservation<R, A> {
    /// Creates a reservation guarded by the live current chunk.
    #[inline]
    pub(in crate::local_arena) fn from_current(ticket: R, arena: &LocalArena<A>, chunk_ptr: NonNull<LocalChunk<A>>) -> Self {
        let chunk_ref = arena.acquire_current_chunk_ref(chunk_ptr);
        Self { ticket, chunk_ref }
    }

    /// Creates a reservation guarded by a dedicated oversized chunk.
    #[inline]
    pub(in crate::local_arena) fn from_oversized(ticket: R, mutator: &ChunkMutator<A, LocalChunk<A>>) -> Self {
        Self {
            ticket,
            chunk_ref: acquire_chunk_ref_from_mutator(mutator),
        }
    }

    /// Initializes a local payload and tags it while `chunk_ref` still
    /// provides the typed proof of its chunk family.
    #[inline]
    pub(in crate::local_arena) fn init_payload<T: ?Sized>(self, initialize: impl FnOnce(R) -> NonNull<T>) -> LocalPayload<A> {
        let Self { ticket, chunk_ref } = self;
        chunk_ref.initialize_and_transfer(|chunk_ref| {
            let result = initialize(ticket);
            // SAFETY: successful initialization produced `result` in the
            // reservation's chunk, and `chunk_ref` remains live until after
            // the family tag is created.
            unsafe { LocalPayload::from_chunk_ref(result.cast::<u8>(), chunk_ref) }
        })
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Try to reserve uninitialized storage for one `T` in the current
    /// chunk. Returns a [`Uninit`] ticket whose lifetime is bound
    /// to `&self`.
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_local<T>(&self) -> Option<Uninit<'_, T>> {
        let ticket = self.current().try_alloc_uninit_local::<T>(&self.current_has_reference)?;
        // SAFETY: reference handouts retain the chunk until an exclusive arena
        // operation, which cannot overlap this borrow.
        Some(unsafe { ticket.rebind() })
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Try to reserve uninitialized storage for `len` consecutive `T`s
    /// in the current chunk.
    #[inline(always)]
    pub(crate) fn try_reserve_local_slice<T>(&self, len: usize) -> Option<Uninit<'_, [T]>> {
        let ticket = self.current().try_alloc_uninit_slice_local::<T>(len, &self.current_has_reference)?;
        // SAFETY: reference handouts retain the chunk for this borrow.
        Some(unsafe { ticket.rebind() })
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Like [`Self::try_reserve_local_slice`] but takes the precomputed
    /// byte size; the slice-copy/clone fast paths hold an existing
    /// `&[T]` and compute `size_of_val(src)` once outside the refill
    /// loop, sparing the inner reservation a `checked_mul` overflow
    /// guard.
    ///
    /// # Safety
    ///
    /// `size` must equal `size_of::<T>() * len` (without overflow).
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_local_slice_with_size<T>(&self, len: usize, size: usize) -> Option<Uninit<'_, [T]>> {
        // SAFETY: required by this function's contract.
        let ticket = unsafe {
            self.current()
                .try_alloc_uninit_slice_with_size_local::<T>(len, size, &self.current_has_reference)
        }?;
        // SAFETY: reference handouts retain the chunk for this borrow.
        Some(unsafe { ticket.rebind() })
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Like [`Self::try_reserve_local_slice`] but reserves the shared-owner
    /// freeze prefix (`[strong][pad][len]`) ahead of the payload so the
    /// resulting buffer can later be frozen into a [`LocalBox<[T]>`](crate::LocalBox)
    /// or [`LocalRc<[T]>`](crate::LocalRc) in place with no copy (see the
    /// [`LocalVec`](crate::LocalVec) freeze paths).
    ///
    /// As with the other reference reservations no chunk refcount is taken
    /// here: the chunk is pinned via the local-reference marker and the
    /// refcount is acquired only at freeze time.
    #[inline(always)]
    pub(crate) fn try_reserve_freezable_slice<T>(&self, len: usize) -> Option<Uninit<'_, [T]>> {
        let ticket = self
            .current()
            .try_alloc_freezable_slice_local::<T>(len, &self.current_has_reference)?;
        // SAFETY: reference handouts retain the chunk for this borrow.
        Some(unsafe { ticket.rebind() })
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Try to reserve `len` consecutive bytes in the current chunk.
    /// Byte-slice fast path that skips alignment math and overflow checks.
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_local_bytes(&self, len: usize) -> Option<Uninit<'_, [u8]>> {
        let ticket = self.current().try_alloc_bytes_local(len, &self.current_has_reference)?;
        // SAFETY: reference handouts retain the chunk for this borrow.
        Some(unsafe { ticket.rebind() })
    }

    /// Tries to reserve uninitialized storage for a smart-pointer value.
    ///
    /// The returned reservation owns the guarded chunk reference through
    /// initialization. On success, initialization transfers that reference to
    /// the smart-pointer owner; on unwind, the guard releases it.
    // The outer allocation loop retries `None`; returning it after consuming
    // this reservation would therefore spin without restoring progress.
    // #[gamma::skip(fn_value.none, reason = "Returning None after a successful bump reservation causes caller retry loops to consume no reusable state and spin forever.")]
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_shared<T>(&self) -> Option<SmartReservation<Uninit<'_, T>, A>> {
        let mutator = self.current();
        let ticket = mutator.try_alloc_uninit::<T>()?;
        let chunk_ptr = mutator
            .chunk_ptr()
            .expect("a successful reservation proves the current mutator owns a chunk");
        // SAFETY: the current chunk remains installed for this borrow, and the
        // reservation acquired ownership through `from_current` before return.
        let ticket = unsafe { ticket.rebind() };
        // Returning `None` here discards a consumed bump reservation and makes
        // the caller retry without progress.
        // #[gamma::skip(option.some_to_none, reason = "Replacing the successful reservation with None makes the outer smart-allocation retry loop spin after consuming current-chunk capacity.")]
        Some(SmartReservation::from_current(ticket, self, chunk_ptr))
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Try to reserve uninitialized storage for `len` consecutive `T`s
    /// in the current chunk, taking the precomputed payload byte
    /// size; the slice-copy fast paths hold an existing `&[T]` and
    /// compute `size_of_val(src)` once outside the refill loop, sparing
    /// the inner reservation a `checked_mul` overflow guard.
    ///
    /// Includes a thin-pointer DST length prefix immediately before
    /// the payload — see [`ChunkMutator::try_alloc_uninit_slice_prefixed`].
    ///
    /// # Safety
    ///
    /// `payload_bytes` must equal `size_of::<T>() * len` (without
    /// overflow).
    #[inline(always)]
    pub(in crate::local_arena) unsafe fn try_reserve_shared_slice_with_size<T>(
        &self,
        len: usize,
        payload_bytes: usize,
    ) -> Option<SmartReservation<Uninit<'_, [T]>, A>> {
        let mutator = self.current();
        // SAFETY: required by this function's contract.
        let ticket = unsafe { mutator.try_alloc_uninit_slice_prefixed_with_size::<T>(len, payload_bytes) }?;
        let chunk_ptr = mutator
            .chunk_ptr()
            .expect("a successful reservation proves the current mutator owns a chunk");
        // SAFETY: the current chunk remains installed for this borrow, and
        // `from_current` acquires ownership before returning.
        // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        Some(SmartReservation::from_current(unsafe { ticket.rebind() }, self, chunk_ptr))
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Try to reserve storage for one strong-prefixed smart-pointer value in
    /// the current chunk. The ticket addresses the payload; the selected
    /// strong-count policy already initialized its prefix to `1`.
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_strong_prefixed_value<T>(&self) -> Option<SmartReservation<Uninit<'_, T>, A>> {
        let (ticket, chunk_ptr) = self.current().try_alloc_strong_prefixed_value::<LocalStrong, T>()?;
        // SAFETY: the current chunk remains installed for this borrow, and
        // `from_current` acquires ownership before returning.
        // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        Some(SmartReservation::from_current(unsafe { ticket.rebind() }, self, chunk_ptr))
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Slice form of [`Self::try_reserve_strong_prefixed_value`]: reserves a strong
    /// prefix, slice-length metadata, and `len` `T`s.
    #[inline(always)]
    pub(in crate::local_arena) fn try_reserve_strong_prefixed_slice<T>(&self, len: usize) -> Option<SmartReservation<Uninit<'_, [T]>, A>> {
        let (ticket, chunk_ptr) = self.current().try_alloc_strong_prefixed_slice::<LocalStrong, T>(len)?;
        // SAFETY: the current chunk remains installed for this borrow, and
        // `from_current` acquires ownership before returning.
        // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        Some(SmartReservation::from_current(unsafe { ticket.rebind() }, self, chunk_ptr))
    }

    // #[gamma::skip(fn_value.none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    /// Like [`Self::try_reserve_strong_prefixed_slice`] but takes the precomputed
    /// payload byte size (held by callers with a live `&[T]`).
    ///
    /// # Safety
    ///
    /// `payload_bytes` must equal `size_of::<T>() * len` (without overflow).
    #[inline(always)]
    pub(in crate::local_arena) unsafe fn try_reserve_strong_prefixed_slice_with_size<T>(
        &self,
        len: usize,
        payload_bytes: usize,
    ) -> Option<SmartReservation<Uninit<'_, [T]>, A>> {
        // SAFETY: required by this function's contract.
        let (ticket, chunk_ptr) = unsafe {
            self.current()
                .try_alloc_strong_prefixed_slice_with_size::<LocalStrong, T>(len, payload_bytes)
        }?;
        // SAFETY: the current chunk remains installed for this borrow, and
        // `from_current` acquires ownership before returning.
        // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        Some(SmartReservation::from_current(unsafe { ticket.rebind() }, self, chunk_ptr))
    }
}

#[cfg(test)]
mod tests {
    use crate::LocalArena;

    #[test]
    fn one_refill_enables_local_reservations_without_retrying() {
        let arena = LocalArena::new();
        assert!(arena.try_reserve_local::<u64>().is_none());
        arena.refill(1024).unwrap();

        let value = arena.try_reserve_local::<u64>().unwrap().init(37);
        let words = arena.try_reserve_local_slice::<u32>(2).unwrap().init_copy_from_slice(&[11, 13]);
        let sized_words = arena
            .try_reserve_local_slice_with_size::<u16>(2, size_of::<[u16; 2]>())
            .unwrap()
            .init_copy_from_slice(&[17, 19]);
        let freezable = arena.try_reserve_freezable_slice::<u32>(2).unwrap().init_copy_from_slice(&[23, 29]);
        let bytes = arena.try_reserve_local_bytes(3).unwrap().init_copy_from_slice(b"buf");

        assert_eq!(*value, 37);
        assert_eq!(words, [11, 13]);
        assert_eq!(sized_words, [17, 19]);
        assert_eq!(freezable, [23, 29]);
        assert_eq!(bytes, b"buf");
    }
}
