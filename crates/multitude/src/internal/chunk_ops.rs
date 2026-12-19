// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Common operations for atomic and local arena chunks.

use core::marker::PhantomData;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use crate::internal::thin_dst::StrongPrefix;

/// A nullable intrusive-list link that retains the linked chunk family.
///
/// The storage pointer remains one word wide, but the type prevents a
/// `LocalChunk` list from accepting a link to an atomic `Chunk`.
pub(crate) struct ChunkLink<C: ?Sized> {
    header: *mut u8,
    _chunk: PhantomData<*mut C>,
}

impl<C: ?Sized> Copy for ChunkLink<C> {}

impl<C: ?Sized> Clone for ChunkLink<C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: ?Sized> ChunkLink<C> {
    /// Creates the null link used to terminate an intrusive list.
    pub(crate) const fn null() -> Self {
        Self {
            header: ptr::null_mut(),
            _chunk: PhantomData,
        }
    }

    /// Creates a link from a typed chunk header.
    pub(crate) fn from_chunk(chunk: NonNull<C>) -> Self {
        Self {
            header: chunk.cast::<u8>().as_ptr(),
            _chunk: PhantomData,
        }
    }

    /// Rebuilds a typed link from storage previously written by [`ChunkOps`].
    ///
    /// # Safety
    ///
    /// A non-null pointer must identify the initialized base of a live chunk
    /// whose type is exactly `C`.
    pub(crate) unsafe fn from_header(header: *mut u8) -> Self {
        Self {
            header,
            _chunk: PhantomData,
        }
    }

    /// Returns the thin header address stored in this link.
    pub(crate) const fn as_ptr(self) -> *mut u8 {
        self.header
    }

    /// Reports whether this link terminates the list.
    pub(crate) const fn is_null(self) -> bool {
        self.header.is_null()
    }
}

/// Operations shared by both chunk ownership families.
///
/// The chunk type remains part of the handle's raw-pointer type so a local
/// handle cannot adopt storage owned by an atomic chunk.
///
/// # Safety
///
/// Implementations must ensure the following properties for every `Self`:
///
/// - header recovery returns the initialized base of exactly the same live
///   allocation, with its original provenance and metadata;
/// - payload pointers and capacities describe one contiguous range inside
///   that allocation and never exceed its `isize::MAX`-bounded layout;
/// - intrusive links are written only through the link operations and retain
///   this chunk family;
/// - a successful final-reference transition gives the caller exclusive
///   reclamation rights, and no reference remains live;
/// - `FreezablePrefix` initializes the prefix layout consumed by an eventual
///   owner of this chunk family.
pub(crate) unsafe trait ChunkOps<A: Allocator + Clone> {
    /// The prefix policy used by buffers that freeze in this chunk family.
    type FreezablePrefix: StrongPrefix;

    /// Recovers the thin chunk header from a value in the first chunk tile.
    ///
    /// # Safety
    ///
    /// `value` must point into the first `CHUNK_ALIGN` bytes of a live `Self`
    /// chunk whose allocation base is aligned to `CHUNK_ALIGN`.
    ///
    /// The returned pointer identifies the initialized allocation base for
    /// exactly `Self` and preserves the original allocation provenance.
    unsafe fn header_from_value_ptr(value: NonNull<u8>) -> NonNull<u8>;

    /// Rebuilds the chunk's fat pointer from a thin header.
    ///
    /// # Safety
    ///
    /// `header` must identify the initialized allocation base of exactly
    /// `Self`, with that allocation's live provenance. The capacity field is
    /// read at its fixed offset from this base.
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

    /// Reads the intrusive retired-list link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive link access.
    unsafe fn next(chunk: NonNull<Self>) -> ChunkLink<Self>;

    /// Writes the intrusive retired-list link.
    ///
    /// # Safety
    ///
    /// The chunk must be live and the caller must have exclusive link access.
    unsafe fn set_next(chunk: NonNull<Self>, next: ChunkLink<Self>);

    /// Records wasted capacity when a mutator retires.
    ///
    /// # Safety
    ///
    /// The chunk must be live and owned by the caller.
    #[cfg(any(test, feature = "stats"))]
    unsafe fn record_retire(chunk: NonNull<Self>, wasted: u32);
}

#[cfg(test)]
mod tests {
    use super::ChunkLink;

    #[test]
    #[expect(clippy::clone_on_copy, reason = "the test explicitly covers Clone rather than Copy")]
    fn explicit_clone_preserves_a_null_chunk_link() {
        let cloned = ChunkLink::<()>::null().clone();

        assert!(cloned.as_ptr().is_null());
    }
}
