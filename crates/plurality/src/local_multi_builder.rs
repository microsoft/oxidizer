// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this builder in parity with `multi_builder.rs` using
// the checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

use allocator_api2::alloc::{Allocator, Global};

use crate::LocalMultiPool;
use crate::multi_pool::{ChunkSizing, DEFAULT_CHUNK_BYTES};

/// Configures and builds a [`LocalMultiPool`].
///
/// ```
/// let pool = plurality::LocalMultiPool::builder()
///     .chunk_bytes(8192)
///     .max_layouts(16)
///     .build();
/// assert_eq!(pool.max_layouts(), Some(16));
/// ```
pub struct LocalMultiPoolBuilder<A: Allocator + Clone = Global> {
    sizing: ChunkSizing,
    max_chunks: Option<u32>,
    max_layouts: Option<usize>,
    allocator: A,
    _not_send_sync: core::marker::PhantomData<alloc::rc::Rc<()>>,
}

impl<A: Allocator + Clone> core::fmt::Debug for LocalMultiPoolBuilder<A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct(core::any::type_name::<Self>())
            .field("sizing", &self.sizing)
            .field("max_chunks", &self.max_chunks)
            .field("max_layouts", &self.max_layouts)
            .finish_non_exhaustive()
    }
}

impl LocalMultiPoolBuilder<Global> {
    /// Creates a builder with the default byte target, unbounded growth, and
    /// the global allocator.
    ///
    /// Crate-internal: the public entry point is
    /// [`LocalMultiPool::builder`](crate::LocalMultiPool::builder), per the builder
    /// convention that a builder is obtained from its target type.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            // #[gamma::skip(expr.increment, reason = "The default byte target is aligned so adding one byte cannot cross the next slot-stride boundary.")]
            sizing: ChunkSizing::Bytes(DEFAULT_CHUNK_BYTES),
            max_chunks: None,
            max_layouts: None,
            allocator: Global,
            _not_send_sync: core::marker::PhantomData,
        }
    }
}

impl<A: Allocator + Clone> LocalMultiPoolBuilder<A> {
    /// Sets a byte target for chunk sizing.
    ///
    /// This lets layouts of very different sizes commit comparable memory per
    /// growth step.
    ///
    /// Each layout pool derives its own slot count by dividing the target by
    /// its slot stride, rounded down to a power of two and clamped to at least
    /// one slot. The builder uses whichever sizing method appears last in the
    /// chain.
    #[must_use]
    pub fn chunk_bytes(mut self, bytes: usize) -> Self {
        self.sizing = ChunkSizing::Bytes(bytes);
        self
    }

    /// Sizes chunks from a requested slot count.
    ///
    /// The request is bounded and rounded up to the next power of two before a
    /// layout pool reduces it for chunk-layout overflow. Each layout starts
    /// from that normalized count, so read
    /// [`LocalMultiPool::chunk_size_of`](crate::LocalMultiPool::chunk_size_of) for the
    /// effective per-layout value. The builder uses whichever sizing method
    /// appears last in the chain.
    #[must_use]
    pub fn chunk_size(mut self, slots_per_chunk: u32) -> Self {
        self.sizing = ChunkSizing::Slots(slots_per_chunk);
        self
    }

    /// Caps the number of chunks **per internal layout pool**. Omit for
    /// unbounded growth.
    ///
    /// The effective cap for a layout is the smaller of this and the ceiling
    /// its chunk size permits; read it back with
    /// [`LocalMultiPool::max_chunks_of`](crate::LocalMultiPool::max_chunks_of).
    #[must_use]
    pub fn max_chunks(mut self, max: u32) -> Self {
        self.max_chunks = Some(max);
        self
    }

    /// Caps the number of internal layout pools. Omit for unbounded growth.
    ///
    /// Once reached, allocating a value that would need a new layout pool
    /// reports capacity exhaustion rather than creating one.
    #[must_use]
    pub fn max_layouts(mut self, max: usize) -> Self {
        self.max_layouts = Some(max);
        self
    }

    /// Swaps in a custom allocator for chunk allocations.
    ///
    /// Each layout pool owns its own clone, so the allocator must be
    /// cloneable.
    ///
    /// The allocator may allocate from, and free into, the pool it serves.
    /// Reentrant allocator behavior, including behavior triggered by `Clone`,
    /// must terminate. Use a reentry guard or fallback when a nested operation
    /// would otherwise call the same allocator again.
    #[must_use]
    pub fn allocator<A2: Allocator + Clone>(self, allocator: A2) -> LocalMultiPoolBuilder<A2> {
        LocalMultiPoolBuilder {
            sizing: self.sizing,
            max_chunks: self.max_chunks,
            max_layouts: self.max_layouts,
            allocator,
            _not_send_sync: core::marker::PhantomData,
        }
    }

    /// Builds the pool.
    ///
    /// # Panics
    ///
    /// Panics if the requested `chunk_bytes` or `chunk_size` is `0`, or if
    /// `chunk_size` is greater than `2^31` (the largest `u32` whose next power
    /// of two is representable).
    #[must_use]
    #[cold]
    pub fn build(self) -> LocalMultiPool<A> {
        let sizing = self.sizing.validate();
        LocalMultiPool::from_parts(sizing, self.max_chunks, self.max_layouts, self.allocator)
    }
}
