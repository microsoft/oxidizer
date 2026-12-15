// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! [`ChunkRef`] owns a single strong reference on a `Chunk` or `LocalChunk`.
//!
//! Centralizes linear "+1" chunk ownership used by smart pointers and
//! in-flight slot initialization.

use core::marker::PhantomData;
use core::mem;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::internal::chunk::Chunk;
use crate::internal::chunk_ops::ChunkOps;

/// Owns a strong reference on a chunk selected by `C`; releases it on drop.
pub(crate) struct ChunkRef<A: Allocator + Clone, C: ?Sized + ChunkOps<A> = Chunk<A>> {
    chunk: NonNull<C>,
    _phantom: PhantomData<(*const C, A)>,
}

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> ChunkRef<A, C> {
    /// Adopts a pre-existing +1 strong reference on `chunk`.
    ///
    /// # Safety
    ///
    /// Caller must own a strong reference on `chunk` whose ownership
    /// is transferred to this `ChunkRef`. After this call the caller
    /// must not release that same reference through any other path.
    #[inline]
    pub(crate) unsafe fn adopt(chunk: NonNull<C>) -> Self {
        Self {
            chunk,
            _phantom: PhantomData,
        }
    }

    /// Recovers a [`ChunkRef`] from a pointer to a value living inside
    /// the chunk's payload. Adopts a +1 the caller owns.
    ///
    /// # Safety
    ///
    /// - `value` must point inside the payload of a live chunk whose type is
    ///   exactly `C`, and lie within the first `CHUNK_ALIGN` bytes of that
    ///   chunk's `CHUNK_ALIGN`-aligned allocation.
    /// - Caller must own a strong reference on that exact `C` chunk whose
    ///   ownership is transferred to this `ChunkRef`.
    #[inline]
    pub(crate) unsafe fn from_value_ptr<T: ?Sized>(value: NonNull<T>) -> Self {
        // SAFETY: the first-tile and aligned-base contract makes address
        // recovery select the nonnull initialized base of exactly this chunk,
        // preserving the allocation's provenance. The transferred +1 keeps
        // that header live through fat-pointer reconstruction.
        unsafe {
            // SAFETY: `value` is in the first chunk tile by the caller contract.
            let header = C::header_from_value_ptr(value.cast::<u8>());
            let chunk_fat = C::header_to_fat(header.as_ptr());
            Self {
                chunk: NonNull::new_unchecked(chunk_fat),
                _phantom: PhantomData,
            }
        }
    }

    /// Cancels release-on-drop and returns the chunk pointer with +1 live.
    #[inline]
    pub(crate) fn forget(self) -> NonNull<C> {
        let chunk = self.chunk;
        mem::forget(self);
        chunk
    }
}

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> Drop for ChunkRef<A, C> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: this `ChunkRef` owns exactly one +1 strong reference
        // on `chunk` by its construction contract; we are releasing
        // that reference now.
        unsafe {
            if C::dec_ref(self.chunk) {
                C::teardown_and_release(self.chunk);
            }
        }
    }
}
