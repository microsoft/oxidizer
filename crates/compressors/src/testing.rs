// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared fixtures and helpers for this crate's own tests.
//!
//! Anything used by more than one test module lives here, so the production modules carry only
//! production code. Module-local helpers stay where they are used.

use std::alloc::{AllocError, Allocator, Global, Layout};
use std::num::NonZeroUsize;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use bytesbuf::alloc::BufferAllocator;
use bytesbuf::{BytesBuf, BytesView};

use crate::core::{Compress, Compression, CompressionInternal, Destination, Output};
use crate::{Error, Resources, Result};

/// The general-purpose allocator owned by the unit-test binary.
pub(crate) static MEMORY: LazyLock<BufferAllocator> = LazyLock::new(BufferAllocator::global);

/// The general-purpose compression resources owned by the unit-test binary.
pub(crate) static RESOURCES: LazyLock<Resources> = LazyLock::new(Resources::new);

/// Operations requested from a [`counting_memory`] allocator.
#[derive(Clone, Debug, Default)]
pub(crate) struct MemoryActivity {
    reservations: Arc<AtomicUsize>,
}

impl MemoryActivity {
    /// The number of buffer allocations from the allocator.
    pub(crate) fn reservations(&self) -> usize {
        self.reservations.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CountingAllocator {
    activity: MemoryActivity,
}

// SAFETY: Delegates directly to `Global`.
unsafe impl Allocator for CountingAllocator {
    fn allocate(&self, layout: Layout) -> std::result::Result<NonNull<[u8]>, AllocError> {
        self.activity.reservations.fetch_add(1, Ordering::SeqCst);
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Forwarding to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// An allocator that records how many allocations the crate requests from it.
pub(crate) fn counting_memory() -> (CountingAllocator, MemoryActivity) {
    let activity = MemoryActivity::default();
    (
        CountingAllocator {
            activity: activity.clone(),
        },
        activity,
    )
}

/// A view over `bytes`.
pub(crate) fn view(bytes: &[u8]) -> BytesView {
    BytesBuf::from_slice(bytes).into_view()
}

/// A view over `bytes` split into `segment`-sized spans, exercising the multi-segment paths.
pub(crate) fn fragmented(bytes: &[u8], segment: usize) -> BytesView {
    BytesView::from_views(bytes.chunks(segment).map(|s| BytesBuf::from_slice(s).into_view()))
}

/// A chunk size, for the builders and pumps that require a non-zero one.
///
/// # Panics
///
/// Panics if `size` is zero, which is a mistake in the calling test.
pub(crate) fn chunk(size: usize) -> NonZeroUsize {
    NonZeroUsize::new(size).unwrap()
}

/// A fixture that only ever reports progress, for exercising callers that must keep polling rather
/// than treat a progress step as output.
#[derive(Debug)]
pub(crate) struct ProgressCompression {
    pulls: Arc<AtomicUsize>,
}

impl ProgressCompression {
    pub(crate) fn new(pulls: Arc<AtomicUsize>) -> Self {
        Self { pulls }
    }
}

impl Compression for ProgressCompression {
    type Mode = Compress;
}

impl CompressionInternal for ProgressCompression {
    fn push(&mut self, _input: BytesView) -> Result<()> {
        Ok(())
    }

    fn end_input(&mut self) {}

    fn pull(&mut self, _into: Destination) -> Result<Output> {
        self.pulls.fetch_add(1, Ordering::Relaxed);
        Ok(Output::Progress)
    }

    // No caller on this fixture path asks for the byte counters. They exist only
    // because the trait requires them.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn total_in(&self) -> u64 {
        0
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn total_out(&self) -> u64 {
        0
    }
}

/// A fixture that always asks for input and always rejects it, for exercising callers that must
/// propagate a `push` failure rather than the specific reasons a real engine's `push` can fail.
#[derive(Debug)]
pub(crate) struct RejectsPush;

impl Compression for RejectsPush {
    type Mode = Compress;
}

impl CompressionInternal for RejectsPush {
    // If this fixture accepts input, it asks for input
    // endlessly instead. The mutant hangs rather than failing, so no verdict is available.
    fn push(&mut self, _input: BytesView) -> Result<()> {
        Err(Error::invalid_state("this fixture always rejects pushed input"))
    }

    fn end_input(&mut self) {}

    fn pull(&mut self, _into: Destination) -> Result<Output> {
        Ok(Output::NeedInput)
    }

    // No caller on this fixture path asks for the byte counters. They exist only
    // because the trait requires them.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn total_in(&self) -> u64 {
        0
    }

    #[cfg_attr(coverage_nightly, coverage(off))]
    fn total_out(&self) -> u64 {
        0
    }
}
