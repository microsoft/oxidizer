// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(test))]
use alloc::boxed::Box;
use core::num::NonZero;
use core::ptr::NonNull;
use core::sync::atomic::{self, AtomicUsize};

use bytes::Bytes;
use smallvec::SmallVec;

use crate::mem::{BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
use crate::{BytesView, MAX_INLINE_SPANS, Span};

impl From<Bytes> for BytesView {
    /// Converts a [`Bytes`] instance into a `BytesView`.
    ///
    /// This operation is always zero-copy, though does cost a small dynamic allocation.
    fn from(value: Bytes) -> Self {
        if value.is_empty() {
            // Preserve the zero-span creation metric without allocating an owner for no data.
            return Self::from_spans_reversed(SmallVec::new());
        }

        non_empty_bytes_to_view(
            value,
            NonZero::new(BlockSize::MAX).expect("BlockSize::MAX is non-zero by definition"),
        )
    }
}

/// An implementation of `BlockRef` that reuses immutable memory of an owned `Bytes` instance.
struct BytesBlock {
    // This field exists to keep the Bytes alive. The data within is accessed directly via pointers.
    _inner: Bytes,

    ref_count: AtomicUsize,
}

impl BytesBlock {
    pub(crate) const fn new(inner: Bytes) -> Self {
        Self {
            _inner: inner,
            ref_count: AtomicUsize::new(1),
        }
    }
}

// SAFETY: We must guarantee thread-safety. We do.
unsafe impl BlockRefDynamic for BytesBlock {
    type State = Self;

    fn clone(state_ptr: NonNull<Self::State>) -> NonNull<Self::State> {
        // SAFETY: The state pointer is always valid for reads.
        // We only ever created shared references to the block state - it exists just to track the
        // reference count.
        let state = unsafe { state_ptr.as_ref() };

        // Relaxed because incrementing reference count is independent of any other state.
        state.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

        // We reuse the same state between all clones.
        state_ptr
    }

    fn drop(state_ptr: NonNull<Self::State>) {
        // SAFETY: The state pointer is always valid for reads.
        // We only ever created shared references to the block state - it exists just to track the
        // reference count.
        let state = unsafe { state_ptr.as_ref() };

        // Release because we are releasing the synchronization block for the memory block state.
        if state.ref_count.fetch_sub(1, atomic::Ordering::Release) != 1 {
            return;
        }

        // This was the last reference, so we can deallocate the block.
        // All we need to do is deallocate the block object - dropping the Bytes field
        // will cleanup the memory capacity provided by the Bytes instance.

        // Ensure that we have observed all writes into the block from other threads.
        // On x86 this does nothing but on weaker memory models writes could be delayed.
        crate::sync_fence::fence(atomic::Ordering::Acquire);

        // SAFETY: No more references exist, we can resurrect the object inside a Box and drop.
        drop(unsafe { Box::from_raw(state_ptr.as_ptr()) });
    }
}

/// Creates immutable spans that share one owned `Bytes` without copying it.
fn non_empty_bytes_to_view(bytes: Bytes, max_span_len: NonZero<BlockSize>) -> BytesView {
    assert!(!bytes.is_empty());

    let len = bytes.len();
    let data_ptr = NonNull::new(bytes.as_ptr().cast_mut())
        .expect("guarded by 'is zero sized Bytes' check upstream - non-empty Bytes must have non-null capacity pointer");
    let block_ptr =
        NonNull::new(Box::into_raw(Box::new(BytesBlock::new(bytes)))).expect("we just allocated it - it cannot possibly be null");

    // SAFETY: block_ptr must remain valid until the dynamic fns drop() is called. Yep, it does.
    // We only ever created shared references to the block state - it exists just to track the
    // reference count.
    let mut block_ref = Some(unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) });
    let span_count = len.div_ceil(max_span_len.get() as usize);
    let mut spans: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::with_capacity(span_count);
    let mut offset = 0_usize;

    while offset < len {
        let remaining = len.checked_sub(offset).expect("offset is advanced only within the Bytes length");
        let span_len = remaining.min(max_span_len.get() as usize);
        let next_offset = offset.checked_add(span_len).expect("span end cannot exceed the Bytes length");

        let span_block_ref = if next_offset == len {
            // The last span keeps the original reference. Earlier spans retain clones so the
            // backing Bytes is released exactly when the last view no longer references it.
            block_ref.take().expect("one original block reference exists until the final span")
        } else {
            block_ref
                .as_ref()
                .expect("one original block reference exists until the final span")
                .clone()
        };

        let span_len: BlockSize = span_len.try_into().expect("span length is bounded by BlockSize::MAX");

        // SAFETY: offset is less than len, so it remains within the initialized Bytes allocation.
        let span_start = unsafe { data_ptr.add(offset) };

        // SAFETY: The Bytes owns this initialized range. All access through the spans is
        // immutable and span_block_ref keeps the Bytes owner alive until the final reference is
        // dropped.
        let span = unsafe { Span::new(span_start, span_len, span_block_ref) };
        spans.push(span);
        offset = next_offset;
    }

    spans.reverse();
    BytesView::from_spans_reversed(spans)
}

const BLOCK_REF_FNS: BlockRefVTable<BytesBlock> = BlockRefVTable::from_trait();

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use new_zealand::nz;
    use static_assertions::assert_impl_all;

    use super::*;

    assert_impl_all!(BytesBlock: Send, Sync);

    /// Provides static bytes and records when `Bytes` releases its owner.
    struct TrackedOwner {
        data: &'static [u8],
        drop_count: Arc<AtomicUsize>,
    }

    impl AsRef<[u8]> for TrackedOwner {
        fn as_ref(&self) -> &[u8] {
            self.data
        }
    }

    impl Drop for TrackedOwner {
        fn drop(&mut self) {
            self.drop_count.fetch_add(1, atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn gamma_survivor_bytes_state_clone_counts() {
        let state = NonNull::from(Box::leak(Box::new(BytesBlock::new(Bytes::from_static(b"prime")))));
        // SAFETY: This initialized Box was transferred into one dynamic owned reference.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
        let clone = <BytesBlock as BlockRefDynamic>::clone(state);
        // SAFETY: Both dynamic references keep the state live.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 2);
        <BytesBlock as BlockRefDynamic>::drop(clone);
        // SAFETY: The original dynamic reference still owns the state.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
        <BytesBlock as BlockRefDynamic>::drop(state);
    }

    #[test]
    fn multiple_bytes_spans_retain_shared_owner_until_last_drop() {
        let drop_count = Arc::new(AtomicUsize::new(0));
        let bytes = Bytes::from_owner(TrackedOwner {
            data: b"abcdefgh",
            drop_count: Arc::clone(&drop_count),
        });
        let data_ptr = bytes.as_ptr();
        let view = non_empty_bytes_to_view(bytes, nz!(3));

        let slices: Vec<_> = view.slices().map(|(slice, _)| slice).collect();
        assert_eq!(slices.len(), 3);
        assert_eq!(slices[0].as_ptr(), data_ptr);
        assert_eq!(slices[1].as_ptr(), data_ptr.wrapping_add(3));
        assert_eq!(slices[2].as_ptr(), data_ptr.wrapping_add(6));

        let subview = view.range(2..7);
        drop(view);
        assert_eq!(drop_count.load(atomic::Ordering::Relaxed), 0);
        assert_eq!(subview, b"cdefg");

        drop(subview);
        assert_eq!(drop_count.load(atomic::Ordering::Relaxed), 1);
    }
}
