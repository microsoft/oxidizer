// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Single-slot interior-mutable holder for a [`ChunkMutator`].
//!
//! [`CurrentChunk`] wraps `UnsafeCell<ChunkMutator<A, C>>` for the
//! [`Arena`](crate::Arena) and [`LocalArena`](crate::LocalArena) hot paths.
//! `C` selects either [`Chunk`](super::chunk::Chunk) or
//! [`LocalChunk`](super::local_chunk::LocalChunk).
//!
//! # Soundness contract
//!
//! `CurrentChunk` does not track borrows at runtime. The holder must ensure:
//!
//! 1. Single-threaded access (`!Sync` holder).
//! 2. No re-entry during borrow: the shared reference returned by
//!    [`borrow`](CurrentChunk::borrow) must not be held across any
//!    `replace` on the same cell.

use core::cell::UnsafeCell;

use allocator_api2::alloc::Allocator;

use crate::internal::chunk::Chunk;
use crate::internal::chunk_mutator::ChunkMutator;
use crate::internal::chunk_ops::ChunkOps;

/// Interior-mutable single-slot holder for a [`ChunkMutator`]. See
/// module docs for the soundness contract.
#[repr(transparent)]
pub(crate) struct CurrentChunk<A: Allocator + Clone, C: ?Sized + ChunkOps<A> = Chunk<A>>(UnsafeCell<ChunkMutator<A, C>>);

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> CurrentChunk<A, C> {
    /// Wrap an owned mutator.
    #[inline]
    pub(crate) const fn new(mutator: ChunkMutator<A, C>) -> Self {
        Self(UnsafeCell::new(mutator))
    }

    /// Borrow the mutator until the next `replace`.
    #[expect(clippy::inline_always, reason = "hot-path entry; must inline fully for arena performance")]
    #[inline(always)]
    pub(crate) fn borrow(&self) -> &ChunkMutator<A, C> {
        // SAFETY: The holder is !Sync (single-threaded access) and the
        // documented "no re-entry during borrow" contract ensures no
        // overlapping mutable access via `replace`.
        unsafe { &*self.0.get() }
    }

    /// Replace the contained mutator and return the previous one.
    #[inline]
    pub(crate) fn replace(&self, new: ChunkMutator<A, C>) -> ChunkMutator<A, C> {
        // SAFETY: the holder is `!Sync`, so access is single-threaded; the
        // caller must not hold any reference handed out by `borrow` across this
        // call, so replacing the value through `UnsafeCell` introduces no aliasing.
        unsafe { self.0.get().replace(new) }
    }

    /// Replace the contained mutator through an exclusive borrow and return
    /// the previous one.
    #[inline]
    pub(crate) fn replace_mut(&mut self, new: ChunkMutator<A, C>) -> ChunkMutator<A, C> {
        core::mem::replace(self.0.get_mut(), new)
    }
}
