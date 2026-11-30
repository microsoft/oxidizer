// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(test))]
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::num::NonZero;
use core::ptr::NonNull;
use core::sync::atomic::{self, AtomicUsize};

use smallvec::SmallVec;

use crate::mem::{BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
use crate::{BytesView, MAX_INLINE_SPANS, Span};

impl From<Vec<u8>> for BytesView {
    /// Converts a [`Vec<u8>`] instance into a `BytesView`.
    ///
    /// This operation is always zero-copy, though does cost a small dynamic allocation.
    fn from(value: Vec<u8>) -> Self {
        if value.is_empty() {
            return Self::new();
        }

        non_empty_vec_to_view(
            value,
            NonZero::new(BlockSize::MAX).expect("BlockSize::MAX is non-zero by definition"),
        )
    }
}

/// An implementation of `BlockRef` that reuses immutable memory of an owned `Vec<u8>` instance.
struct VecBlock {
    // This field exists to keep the Vec alive. The data within is accessed directly via pointers.
    _inner: Vec<u8>,

    ref_count: AtomicUsize,
}

impl VecBlock {
    pub(crate) const fn new(inner: Vec<u8>) -> Self {
        Self {
            _inner: inner,
            ref_count: AtomicUsize::new(1),
        }
    }
}

// SAFETY: We must guarantee thread-safety. We do.
unsafe impl BlockRefDynamic for VecBlock {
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
        // All we need to do is deallocate the block object - dropping the Vec field
        // will cleanup the memory capacity provided by the Vec instance.

        // Ensure that we have observed all writes into the block from other threads.
        // On x86 this does nothing but on weaker memory models writes could be delayed.
        crate::sync_fence::fence(atomic::Ordering::Acquire);

        // SAFETY: No more references exist, we can resurrect the object inside a Box and drop.
        drop(unsafe { Box::from_raw(state_ptr.as_ptr()) });
    }
}

/// Creates immutable spans that share one owned `Vec` without copying it.
fn non_empty_vec_to_view(vec: Vec<u8>, max_span_len: NonZero<BlockSize>) -> BytesView {
    assert!(!vec.is_empty());

    let len = vec.len();
    let data_ptr = NonNull::new(vec.as_ptr().cast_mut())
        .expect("guarded by 'is zero sized Vec' check upstream - non-empty Vec must have non-null capacity pointer");
    let block_ptr = NonNull::new(Box::into_raw(Box::new(VecBlock::new(vec)))).expect("we just allocated it - it cannot possibly be null");

    // SAFETY: block_ptr must remain valid until the dynamic fns drop() is called. Yep, it does.
    // We only ever created shared references to the block state - it exists just to track the
    // reference count.
    let mut block_ref = Some(unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) });
    let span_count = len.div_ceil(max_span_len.get() as usize);
    let mut spans: SmallVec<[Span; MAX_INLINE_SPANS]> = SmallVec::with_capacity(span_count);
    let mut offset = 0_usize;

    while offset < len {
        let remaining = len.checked_sub(offset).expect("offset is advanced only within the Vec length");
        let span_len = remaining.min(max_span_len.get() as usize);
        let next_offset = offset.checked_add(span_len).expect("span end cannot exceed the Vec length");

        let span_block_ref = if next_offset == len {
            // The last span keeps the original reference. Earlier spans retain clones so the
            // backing Vec is released exactly when the last view no longer references it.
            block_ref.take().expect("one original block reference exists until the final span")
        } else {
            block_ref
                .as_ref()
                .expect("one original block reference exists until the final span")
                .clone()
        };

        let span_len: BlockSize = span_len.try_into().expect("span length is bounded by BlockSize::MAX");

        // SAFETY: offset is less than len, so it remains within the initialized Vec allocation.
        let span_start = unsafe { data_ptr.add(offset) };

        // SAFETY: The Vec owns this initialized range. All access through the spans is immutable
        // and span_block_ref keeps the Vec owner alive until the final reference is dropped.
        let span = unsafe { Span::new(span_start, span_len, span_block_ref) };
        spans.push(span);
        offset = next_offset;
    }

    spans.reverse();
    BytesView::from_spans_reversed(spans)
}

const BLOCK_REF_FNS: BlockRefVTable<VecBlock> = BlockRefVTable::from_trait();

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use new_zealand::nz;
    use static_assertions::assert_impl_all;

    use super::*;

    assert_impl_all!(VecBlock: Send, Sync);

    #[test]
    fn gamma_survivor_vec_state_balances_every_clone() {
        let state = NonNull::from(Box::leak(Box::new(VecBlock::new(vec![2, 3, 5]))));
        // SAFETY: The leaked Box was transferred into one dynamic owned reference.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
        let clone = <VecBlock as BlockRefDynamic>::clone(state);
        // SAFETY: Both state handles retain the backing.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 2);
        <VecBlock as BlockRefDynamic>::drop(clone);
        // SAFETY: The original reference remains live.
        assert_eq!(unsafe { state.as_ref() }.ref_count.load(atomic::Ordering::Relaxed), 1);
        <VecBlock as BlockRefDynamic>::drop(state);
    }

    #[test]
    fn multiple_vec_spans_retain_shared_storage() {
        let vec = b"abcdefgh".to_vec();
        let data_ptr = vec.as_ptr();
        let view = non_empty_vec_to_view(vec, nz!(3));

        let slices: Vec<_> = view.slices().map(|(slice, _)| slice).collect();
        assert_eq!(slices.len(), 3);
        assert_eq!(slices[0].as_ptr(), data_ptr);
        assert_eq!(slices[1].as_ptr(), data_ptr.wrapping_add(3));
        assert_eq!(slices[2].as_ptr(), data_ptr.wrapping_add(6));

        let subview = view.range(2..7);
        drop(view);

        assert_eq!(subview, b"cdefg");
    }
}
