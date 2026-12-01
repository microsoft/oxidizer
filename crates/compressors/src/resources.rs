// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Memory and reusable state for compression engines.
//!
//! Compression needs a memory provider for output and a pool for reusable engine state.
//! [`Resources`] stores shared handles to both.

use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use thread_aware::{Thread, ThreadAware};

use crate::pool::Pool;

/// The memory and engine state a compressor or decompressor draws on.
///
/// A builder describes engine behavior. `Resources` supplies memory and reusable engine state.
/// Keep one value per application or per subsystem with separate memory accounting. Clones share
/// the same memory provider and engine pool.
///
/// Production services should construct this type with [`builder`][Self::builder] and supply an
/// application-owned memory provider. [`new`][Self::new] and [`Default::default`] are convenience
/// APIs for examples and demos.
///
/// # Recycling
///
/// Building a compressor allocates and initializes engine state. For a small message, this setup
/// costs about as much as compression. Recycling keeps this state between messages. Recycling is
/// enabled by default. [`pool_capacity(0)`][ResourcesBuilder::pool_capacity] disables it.
///
/// The public contract does not specify which engines are recycled.
///
/// # Relocation
///
/// [`ThreadAware`] lets a runtime report movement between threads. `Resources` relocates the memory
/// provider. A NUMA-aware or per-thread provider can then use memory near the destination thread.
/// The engine pool stays shared because idle engine state has no thread affinity.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "gzip")]
/// # {
/// use bytesbuf::mem::GlobalPool;
/// use compressors::{Resources, gzip};
///
/// // The application owns the provider and passes it to the library.
/// let resources = Resources::builder(GlobalPool::new().into()).build();
///
/// let compressed = gzip::compress(b"hello", &resources)?;
/// assert_eq!(
///     gzip::decompress(compressed, &resources)?.to_vec(),
///     b"hello".to_vec()
/// );
/// # }
/// # Ok::<(), compressors::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Resources {
    memory: OpaqueMemory,
    pool: Pool,
}

impl Resources {
    /// Creates demo resources with a new library-owned memory provider.
    ///
    /// Production services should use [`builder`][Self::builder] and pass an application-owned
    /// provider.
    #[must_use]
    pub fn new() -> Self {
        Self::builder(GlobalPool::new().into()).build()
    }

    /// Starts building resources with an application-owned memory provider.
    ///
    /// Clones of the resulting resources share their engine pool. Separately built values have
    /// separate engine pools.
    pub fn builder(memory: OpaqueMemory) -> ResourcesBuilder {
        ResourcesBuilder { memory, pool: Pool::new() }
    }

    /// The memory provider output buffers are drawn from.
    ///
    /// Also the provider to build input with, so that a message is allocated out of the same memory
    /// it is compressed into.
    #[must_use]
    pub fn memory(&self) -> &OpaqueMemory {
        &self.memory
    }

    /// The engines a compressor or decompressor built from these resources checks out of, and back into.
    #[cfg_attr(
        not(any(test, any_format)),
        expect(dead_code, reason = "only a format module's build method checks an engine out")
    )]
    pub(crate) fn pool(&self) -> &Pool {
        &self.pool
    }
}

/// Configures [`Resources`] before they are used by compression operations.
///
/// The builder retains the required application-owned memory provider and optional engine-pool
/// settings until [`build`][Self::build] materializes the shared resources.
#[derive(Clone, Debug)]
#[must_use]
pub struct ResourcesBuilder {
    memory: OpaqueMemory,
    pool: Pool,
}

impl ResourcesBuilder {
    /// Sets how many idle engines are kept per interchangeable group, where zero stops recycling.
    ///
    /// What counts as a group depends on the engine. The deflate family's compressors are keyed by
    /// container and level because a reset preserves both. Zstd contexts have no key because any
    /// idle context can serve any level after reset. Therefore, the ceiling on retained engines is
    /// this capacity times the number of groups a workload actually reaches, not this capacity
    /// alone.
    ///
    /// The capacity bounds retained idle engines, not active engines. A larger burst builds
    /// additional engines and drops them after use.
    pub fn pool_capacity(mut self, capacity: usize) -> Self {
        self.pool = match capacity {
            0 => Pool::disabled().clone(),
            capacity => Pool::with_capacity(capacity),
        };
        self
    }

    /// Builds the shared compression resources.
    #[must_use]
    pub fn build(self) -> Resources {
        Resources {
            memory: self.memory,
            pool: self.pool,
        }
    }
}

/// Creates demo resources with a new library-owned memory provider.
///
/// Production services should use [`Resources::builder`] and pass an application-owned provider.
impl Default for Resources {
    fn default() -> Self {
        Self::new()
    }
}

/// Relocates the memory provider but keeps the shared engine pool.
impl ThreadAware for Resources {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        // A NUMA-aware or per-thread provider can use memory near the destination thread.
        self.memory.relocate(source, destination);

        // Every clone shares one pool. Idle engine state has no thread affinity, so relocation does
        // not move or drain the pool.
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::MEMORY;

    #[test]
    fn recycling_is_on_by_default_and_its_capacity_is_adjustable() {
        let recycling = Resources::builder(MEMORY.clone().into()).build();
        assert!(recycling.pool().capacity() > 0, "recycling must be the default");

        let plain = Resources::builder(MEMORY.clone().into()).pool_capacity(0).build();
        assert_eq!(plain.pool().capacity(), 0, "a capacity of zero must stop recycling");

        assert_eq!(
            Resources::builder(MEMORY.clone().into()).pool_capacity(4).build().pool().capacity(),
            4,
            "the capacity must be honored"
        );
    }

    #[test]
    fn relocating_moves_the_memory_provider_and_leaves_the_pool_alone() {
        use thread_aware::Relocator;

        use crate::testing::counting_memory;

        let (memory, activity) = counting_memory();
        let mut resources = Resources::builder(OpaqueMemory::new(memory)).pool_capacity(4).build();

        _ = Relocator::between_threads().relocate(&mut resources);

        assert_eq!(activity.relocations(), 1, "the memory provider must be told where it now runs");
        assert_eq!(
            resources.pool().capacity(),
            4,
            "relocation must not disturb the pool, whose whole purpose is to outlive a move"
        );
    }
}
