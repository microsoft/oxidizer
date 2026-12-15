// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Common operations for atomic and local arena chunks.

use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

/// Operations shared by both chunk ownership families.
///
/// The chunk type remains part of the handle's raw-pointer type so a local
/// handle cannot adopt storage owned by an atomic chunk.
pub(crate) trait ChunkOps<A: Allocator + Clone> {
    /// Recovers the thin chunk header from a value in the first chunk tile.
    ///
    /// # Safety
    ///
    /// `value` must point into the first 64 KiB tile of a live `Self` chunk.
    unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8>;

    /// Rebuilds the chunk's fat pointer from a thin header.
    ///
    /// # Safety
    ///
    /// `header` must carry provenance for a live allocation of `Self`.
    unsafe fn header_to_fat(header: *mut u8) -> *mut Self;

    /// Returns a pointer to the first payload byte.
    ///
    /// # Safety
    ///
    /// `chunk` must be live.
    unsafe fn payload_ptr(chunk: NonNull<Self>) -> NonNull<u8>;

    /// Returns the payload capacity.
    ///
    /// # Safety
    ///
    /// `chunk` must reference a live `Self` chunk for the duration of the call.
    unsafe fn capacity(chunk: NonNull<Self>) -> usize;

    /// Releases one strong reference and reports whether it reached zero.
    ///
    /// # Safety
    ///
    /// The caller must own the released reference.
    unsafe fn dec_ref(chunk: NonNull<Self>) -> bool;

    /// Reclaims or caches a zero-reference chunk.
    ///
    /// # Safety
    ///
    /// The caller must hold the unique zero-reference chunk.
    unsafe fn teardown_and_release(chunk: NonNull<Self>);

    /// Releases the refund and one owning mutator reference.
    ///
    /// # Safety
    ///
    /// The caller must own all references being released.
    unsafe fn refund_refs_and_release_one(chunk: NonNull<Self>, refund: usize) -> bool;

    /// Reads the intrusive retired-list link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive link access.
    unsafe fn next(chunk: NonNull<Self>) -> *mut u8;

    /// Writes the intrusive retired-list link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive link access.
    unsafe fn set_next(chunk: NonNull<Self>, next: *mut u8);

    /// Records wasted capacity when a mutator retires.
    ///
    /// # Safety
    ///
    /// The chunk must be live and owned by the caller.
    #[cfg(any(test, feature = "stats"))]
    unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32);
}
