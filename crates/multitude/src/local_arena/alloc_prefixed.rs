// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Length-prefixed allocation for thin smart pointers.
//!
//! `LocalBox` allocations use `[unaligned usize length][T payload]`. `LocalRc`
//! places its strong count before that:
//! `[strong count][padding][unaligned usize length][T payload]`. The `LocalBox`
//! layout requires `align_of::<T>() <= align_of::<usize>()`. Strong-counted
//! layouts add padding for every payload alignment accepted by the arena.

use core::mem;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use crate::internal::thin_dst::{self, LocalPayload, LocalStrong, Strong};
use crate::internal::uninit::copy_bytes_nonoverlapping;
use crate::local_arena::reserve::SmartReservation;
use crate::{AllocError, LocalArena};

/// Byte size of the inline element-count prefix.
pub(in crate::local_arena) const PREFIX_BYTES: usize = mem::size_of::<usize>();

/// Budgets a length-prefixed [`LocalBox<[T]>`](crate::LocalBox) allocation.
///
/// The budget includes the length prefix, payload alignment slack, and payload
/// bytes. Use `worst_case_strong_slice_payload` for strong-counted
/// `LocalRc<[T]>` allocations. It saturates at `usize::MAX` on overflow.
#[inline]
pub(in crate::local_arena) fn worst_case_thin_slice_payload<T>(len: usize) -> usize {
    let elem_size = mem::size_of::<T>();
    let elem_align = mem::align_of::<T>();
    let payload_offset = PREFIX_BYTES.max(elem_align);
    let value_bytes = elem_size.saturating_mul(len);
    payload_offset
        .saturating_add(value_bytes)
        // Account for try_alloc's possible alignment padding (one
        // worst-case align-up at the front of the reservation).
        .saturating_add(elem_align)
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Byte-specialized length-prefixed allocation for `LocalBox<str>`.
    ///
    /// The one-byte payload floor keeps the returned payload address inside the
    /// chunk for empty strings, which header recovery requires.
    #[inline(always)]
    pub(in crate::local_arena) fn impl_alloc_prefixed_shared_bytes(&self, src: &[u8]) -> Result<LocalPayload<A>, AllocError> {
        // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "The allocation also contains a nonempty usize length prefix, so small floor changes keep the empty payload interior and do not change the exposed string")]
        let payload_bytes = src.len().max(1);
        // #[gamma::skip(try.propagate_to_unwrap, reason = "A valid byte slice has at most isize::MAX bytes, leaving room for the one-word prefix within usize")]
        let total = PREFIX_BYTES.checked_add(payload_bytes).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        loop {
            if let Some((uninit, chunk_ptr)) = self.current().try_alloc_bytes_with_chunk(total) {
                let reservation = SmartReservation::from_current(uninit, self, chunk_ptr);
                let payload = reservation.init_payload(|uninit| {
                    let (base, _) = uninit.into_raw_buffer();
                    write_prefixed_payload::<u8>(base, src)
                });
                return Ok(payload);
            }
            // #[gamma::skip(cond.always_true, reason = "Routing through a dedicated chunk instead of a normal chunk does not change allocation or smart-pointer behavior")]
            if self.is_oversized(total) {
                return self.alloc_oversized_shared_with(total, |mutator, _chunk_ptr| {
                    let ticket = mutator
                        .try_alloc_bytes(total)
                        .expect("dedicated oversized chunk sized to fit prefixed byte payload");
                    let reservation = SmartReservation::from_oversized(ticket, mutator);
                    reservation.init_payload(|ticket| {
                        let (base, _) = ticket.into_raw_buffer();
                        write_prefixed_payload::<u8>(base, src)
                    })
                });
            }
            self.refill(total)?;
        }
    }

    /// Copies a slice into a length-prefixed smart-pointer reservation.
    ///
    /// The helper writes the prefix and payload, takes the chunk reference for
    /// the new smart pointer, and returns a pointer to the first payload
    /// element.
    ///
    /// `T` must have `align_of::<T>() <= align_of::<usize>()`; see
    /// module docs.
    #[cfg(any(test, feature = "utf16"))]
    #[inline(always)]
    pub(in crate::local_arena) fn impl_alloc_prefixed_shared<T: Copy>(&self, src: &[T]) -> Result<LocalPayload<A>, AllocError> {
        const {
            assert!(
                mem::align_of::<T>() <= mem::align_of::<usize>(),
                "impl_alloc_prefixed_shared: T's align must not exceed usize's align (PREFIX_BYTES would otherwise not guarantee payload alignment)",
            );
        }
        let elem_size = mem::size_of::<T>();
        let elem_align = mem::align_of::<T>();
        let len = src.len();
        // Payload is at least `elem_align` bytes so the returned payload
        // pointer is strictly inside the chunk (never one-past-end at
        // `chunk_base + CHUNK_ALIGN`), preserving the mask-based chunk
        // recovery invariant used by the smart pointers' `Drop`.
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The byte size of a valid input slice fits in isize, so this product cannot overflow usize.")]
        let payload_bytes = len.checked_mul(elem_size).ok_or(AllocError::CAPACITY_OVERFLOW)?.max(elem_align);
        debug_assert!(
            payload_bytes >= len.saturating_mul(elem_size),
            "prefixed payload reservation omitted source bytes"
        );
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The payload is at most isize::MAX and the prefix is one machine word, so the sum fits in usize.")]
        let total = PREFIX_BYTES.checked_add(payload_bytes).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        // A fresh chunk's payload is `value_align`-aligned and `elem_align` is
        // no larger, so `total` is the exact reservation with no front padding.
        loop {
            // Allocate `total` bytes aligned to `align_of::<T>()` so the
            // payload (at offset PREFIX_BYTES, a multiple of any align
            // ≤ usize's) ends up naturally aligned for `T` reads/writes.
            if let Some((uninit, chunk_ptr)) = self.current().try_alloc_with_chunk(total, elem_align) {
                let reservation = SmartReservation::from_current(uninit, self, chunk_ptr);
                let payload = reservation.init_payload(|uninit| write_prefixed_payload::<T>(uninit.as_non_null(), src));
                return Ok(payload);
            }
            // #[gamma::skip(cond.always_true, reason = "Routing through a dedicated chunk instead of a normal chunk does not change the initialized payload or ownership transfer")]
            if self.is_oversized(total) {
                return self.alloc_oversized_shared_with(total, |mutator, _chunk_ptr| {
                    let (base, _chunk_unused) = mutator
                        .try_alloc_with_chunk(total, elem_align)
                        .expect("dedicated oversized chunk sized to fit prefixed payload");
                    let reservation = SmartReservation::from_oversized(base, mutator);
                    reservation.init_payload(|base| write_prefixed_payload::<T>(base.as_non_null(), src))
                });
            }
            self.refill(total)?;
        }
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocates a strong-counted, length-prefixed payload.
    ///
    /// The caller must reject alignments at or above the arena's smart-pointer
    /// alignment cap.
    #[inline(always)]
    pub(in crate::local_arena) fn alloc_strong_prefixed_copy<T: Copy>(&self, src: &[T]) -> Result<LocalPayload<A>, AllocError> {
        let len = src.len();
        // `src` is a live `&[T]`, so `size_of_val(src)` is a valid usize.
        let payload_bytes = mem::size_of_val(src);
        // SAFETY: `payload_bytes == size_of_val(src) == size_of::<T>() * len`.
        if let Some(reservation) = unsafe { self.try_reserve_strong_prefixed_slice_with_size::<T>(len, payload_bytes) } {
            return Ok(reservation.init_payload(|ticket| ticket.init_copy_from_slice_ptr(src)));
        }
        self.alloc_strong_prefixed_copy_refill::<T>(src, len, payload_bytes)
    }

    /// Refill path for [`Self::alloc_strong_prefixed_copy`].
    #[cold]
    #[inline(never)]
    fn alloc_strong_prefixed_copy_refill<T: Copy>(
        &self,
        src: &[T],
        len: usize,
        payload_bytes: usize,
    ) -> Result<LocalPayload<A>, AllocError> {
        // The refill hint must include every payload byte; otherwise an
        // undersized normal chunk can be selected repeatedly without progress.
        // #[gamma::skip(expr.increment, reason = "Increasing this conservative hint can only select an equal or larger chunk; the exact reservation still determines the initialized result.")]
        let bytes_needed = worst_case_strong_slice_payload::<LocalStrong, T>(len);
        debug_assert!(
            bytes_needed >= payload_bytes,
            "strong-prefixed refill hint must cover the complete source payload"
        );
        loop {
            // SAFETY: `payload_bytes == size_of_val(src) == size_of::<T>() * len`.
            let reserved = unsafe { self.try_reserve_strong_prefixed_slice_with_size::<T>(len, payload_bytes) };
            if let Some(reservation) = reserved {
                return Ok(reservation.init_payload(|ticket| ticket.init_copy_from_slice_ptr(src)));
            }
            // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "Routing through a dedicated chunk or adjusting its conservative one-byte hint does not change the requested slice layout or initialized result")]
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, _chunk_ptr| {
                    // #[gamma::skip(expr.decrement, expr.increment, reason = "The reservation hint may conservatively differ by one byte without changing the requested slice layout or initialized result")]
                    let (ticket, _chunk) = mutator
                        .try_alloc_strong_prefixed_slice::<LocalStrong, T>(len)
                        .expect("dedicated oversized chunk sized to fit strong-prefixed payload");
                    let reservation = SmartReservation::from_oversized(ticket, mutator);
                    reservation.init_payload(|ticket| ticket.init_copy_from_slice_ptr(src))
                });
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent byte hints are rounded by the refill size-class policy and the retry always rechecks the exact slice reservation")]
            self.refill(bytes_needed)?;
        }
    }
}

/// Budgets a strong-counted, length-prefixed slice allocation.
///
/// The budget covers the strong count, slice metadata, payload, and front
/// alignment slack. It serves `LocalRc` slices, `str`, and the growable-buffer
/// freeze prefix.
#[cfg_attr(
    any(test, feature = "utf16"),
    doc = "The [`LocalUtf16String`](crate::strings::LocalUtf16String) allocator uses this budget when the `utf16` feature is enabled."
)]
#[cfg_attr(
    not(any(test, feature = "utf16")),
    doc = "The `LocalUtf16String` allocator uses this budget when the `utf16` feature is enabled."
)]
/// `S::block_align` keeps the hint tight for local strong-count alignments.
#[inline]
pub(crate) fn worst_case_strong_slice_payload<S: Strong, T>(len: usize) -> usize {
    let align = mem::align_of::<T>();
    let value_bytes = mem::size_of::<T>().saturating_mul(len).max(1);
    thin_dst::strong_prefix_bytes_for(align, mem::size_of::<usize>())
        .saturating_add(value_bytes)
        .saturating_add(S::block_align(align))
}

/// Writes a length-prefixed payload and returns its first element.
///
/// Shared between the in-arena fast paths and their dedicated-oversized
/// paths; isolating the unsafe write to one place keeps the call sites
/// trivial.
#[inline(always)]
fn write_prefixed_payload<T: Copy>(base: NonNull<u8>, src: &[T]) -> NonNull<T> {
    let len = src.len();
    // SAFETY: `base` references at least `PREFIX_BYTES + len * size_of::<T>()`
    // bytes of exclusively-owned chunk storage aligned to `align_of::<T>()`
    // (caller's reservation). `write_unaligned::<usize>` needs only u8
    // alignment. `base + PREFIX_BYTES` is T-aligned because PREFIX_BYTES
    // is a multiple of any align ≤ usize's. The payload slot covers
    // `len * elem_size` bytes (the empty-`src` floor in the caller only
    // matters when no copy happens).
    unsafe {
        ptr::write_unaligned(base.as_ptr().cast::<usize>(), len);
        let payload_ptr = base.as_ptr().add(PREFIX_BYTES).cast::<T>();
        // #[gamma::skip(cond.always_false, reason = "The generic non-overlapping copy writes the identical one-byte Copy elements")]
        if const { mem::size_of::<T>() == 1 } {
            copy_bytes_nonoverlapping(src.as_ptr().cast(), payload_ptr.cast(), len);
        } else {
            ptr::copy_nonoverlapping(src.as_ptr(), payload_ptr, len);
        }
        NonNull::new_unchecked(payload_ptr)
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    fn check<T>() {
        let size = mem::size_of::<T>();
        let align = mem::align_of::<T>();
        for len in [0, 1, 2, 7, 8, 255, 4096, usize::MAX / size.max(1), usize::MAX] {
            let payload = (size as u128) * (len as u128);
            let thin = (PREFIX_BYTES.max(align) as u128) + payload + (align as u128);
            assert_eq!(worst_case_thin_slice_payload::<T>(len), usize::try_from(thin).unwrap_or(usize::MAX));
            let prefix = (4 + mem::size_of::<usize>()).div_ceil(align) * align;
            let actual = worst_case_strong_slice_payload::<LocalStrong, T>(len);
            let expected = (prefix as u128) + payload.max(1) + (align as u128);
            assert_eq!(actual, usize::try_from(expected).unwrap_or(usize::MAX));
        }
    }

    #[test]
    fn exact_slice_prefix_geometry_and_overflow() {
        check::<()>();
        check::<u8>();
        check::<u16>();
        check::<u32>();
        check::<u64>();
        check::<u128>();
        check::<[u8; 65]>();
    }
}
