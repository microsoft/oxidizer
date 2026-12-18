// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Memory and reusable state for compression engines.
//!
//! Compression needs a memory provider for output and a pool for reusable engine state.
//! [`Resources`] stores shared handles to both.

use std::alloc::Allocator;

use bytesbuf::alloc::BufferAllocator;
use thread_aware::{Thread, ThreadAware};

use crate::pool::Pool;

/// The allocator and engine state a compressor or decompressor draws on.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "gzip")]
/// # {
/// use compressors::{Resources, gzip};
///
/// let resources = Resources::new();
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
    allocator: BufferAllocator,
    pool: Pool,
}

impl Default for Resources {
    fn default() -> Self {
        Self::new()
    }
}

impl Resources {
    /// Creates resources using the global allocator and enabling engine-state recycling.
    #[must_use]
    pub fn new() -> Self {
        Self {
            allocator: BufferAllocator::global(),
            pool: Pool::new(),
        }
    }

    /// Creates resources drawing output buffers from `allocator` with engine-state recycling.
    #[must_use]
    pub fn new_in<A: Allocator + Send + Sync + 'static>(allocator: A) -> Self {
        Self {
            allocator: BufferAllocator::new(allocator),
            pool: Pool::new(),
        }
    }

    /// Sets how many idle engines are kept per interchangeable group, where zero stops recycling.
    #[must_use]
    pub fn with_pool_capacity(mut self, capacity: usize) -> Self {
        self.pool = match capacity {
            0 => Pool::disabled().clone(),
            capacity => Pool::with_capacity(capacity),
        };
        self
    }

    /// The allocator output buffers are drawn from.
    #[must_use]
    pub fn allocator(&self) -> &BufferAllocator {
        &self.allocator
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

/// Preserves `ThreadAware` compatibility; both `BufferAllocator` and the shared engine pool
/// are thread-agnostic.
impl ThreadAware for Resources {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recycling_is_on_by_default_and_its_capacity_is_adjustable() {
        let recycling = Resources::new();
        assert!(recycling.pool().capacity() > 0, "recycling must be the default");

        let plain = Resources::new().with_pool_capacity(0);
        assert_eq!(plain.pool().capacity(), 0, "a capacity of zero must stop recycling");

        assert_eq!(
            Resources::new().with_pool_capacity(4).pool().capacity(),
            4,
            "the capacity must be honored"
        );

        let mut default_resources = Resources::default();
        assert!(default_resources.allocator().is_global());
        let _ = thread_aware::Relocator::between_threads().relocate(&mut default_resources);

        let hint = std::num::NonZeroUsize::new(16_384).unwrap();
        let hinted = Resources::new_in(BufferAllocator::with_preferred_block_size(std::alloc::Global, hint));
        assert_eq!(crate::CompressorBuilder::new().resolved_chunk_size(&hinted), hint);
        assert_eq!(crate::DecompressorBuilder::new().resolved_chunk_size(&hinted), hint);
        let explicit = std::num::NonZeroUsize::new(4096).unwrap();
        assert_eq!(
            crate::CompressorBuilder::new()
                .output_chunk_size(explicit)
                .resolved_chunk_size(&hinted),
            explicit
        );
    }
}
