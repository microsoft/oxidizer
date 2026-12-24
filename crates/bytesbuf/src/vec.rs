// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(not(test))]
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::mem::{self, MaybeUninit};
use core::num::NonZero;
use core::ptr::NonNull;
use core::sync::atomic::{self, AtomicUsize};

use smallvec::SmallVec;

use crate::constants::split_block_length;
use crate::mem::{Block, BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
use crate::{BytesView, MAX_INLINE_SPANS, Span};

impl From<Vec<u8>> for BytesView {
    /// Converts a [`Vec<u8>`] instance into a `BytesView`.
    ///
    /// This operation is always zero-copy, though does cost a small dynamic allocation.
    fn from(value: Vec<u8>) -> Self {
        // #[gamma::skip(expr.decrement, reason = "distinguishing BlockSize::MAX from BlockSize::MAX - 1 requires a 4 GiB allocation; splitting and boundary behavior are verified via from_vec_with_max_block_size")]
        from_vec_with_max_block_size(value, NonZero::<BlockSize>::MAX)
    }
}

/// Converts a vector through the production path with a controlled block limit.
fn from_vec_with_max_block_size(value: Vec<u8>, max_block_size: NonZero<BlockSize>) -> BytesView {
    // #[gamma::skip(cond.always_false, reason = "VecBlockIterator yields no blocks for an empty vector, so the general path constructs the identical empty view")]
    if value.is_empty() {
        return BytesView::new();
    }

    // A Vec<u8> instance may contain any number of bytes, same as a BytesView. However, each
    // block of memory inside BytesView is limited to BlockSize::MAX, which is a smaller size.
    // Therefore, we may need to chop up the Vec into smaller slices, so each slice fits in
    // a BlockSize. This iterator does the job.
    let vec_blocks = VecBlockIterator::new(value, max_block_size);

    let blocks = vec_blocks.map(|vec| {
        // SAFETY: We must treat the provided memory capacity as immutable. We do, only using
        // it to create a `BytesView` over the immutable data that already exists within.
        // Note that this requirement also extends down the stack - no code that runs in this
        // function is allowed to create an exclusive reference over the data of the `Vec`,
        // even if that exclusive reference is not used for writes (Miri will tell you if you
        // did it wrong).
        unsafe { non_empty_vec_to_immutable_block(vec) }
    });

    let spans = blocks.map(|block| {
        let mut span_builder = block.into_span_builder();

        #[expect(clippy::cast_possible_truncation, reason = "a span can never be larger than BlockSize")]
        let len = NonZero::new(span_builder.remaining_capacity() as BlockSize).expect("splitting Vec cannot yield zero-sized chunks");

        // SAFETY: We know that the data is already initialized; we simply declare this to the
        // SpanBuilder and get it to emit a completed Span from all its contents.
        unsafe {
            span_builder.advance(len.get() as usize);
        }

        span_builder.consume(len)
    });

    // NB! We cannot use `BytesBuf::from_blocks` because it is not guaranteed to use the
    // blocks in the same order as they are provided. Instead, we directly construct the inner
    // span array in the BytesView, which lets us avoid any temporary allocations and resizing.
    let mut spans_reversed: SmallVec<[Span; MAX_INLINE_SPANS]> = spans.collect();

    // Not ideal but 99.999% of the case this is a 1-element array, so it does not matter.
    spans_reversed.reverse();

    BytesView::from_spans_reversed(spans_reversed)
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

/// # Panics
///
/// Panics if the `Vec` is larger than `BlockSize::MAX`.
///
/// # Safety
///
/// The block contents must be treated as immutable because once converted to a `BytesView`,
/// the contents of the `Vec` are accessed via shared references only.
unsafe fn non_empty_vec_to_immutable_block(vec: Vec<u8>) -> Block {
    assert!(!vec.is_empty());

    let len: BlockSize = vec
        .len()
        .try_into()
        .expect("length of Vec<u8> instance was greater than BlockSize::MAX");

    let capacity_ptr = NonNull::new(vec.as_ptr().cast_mut())
        .expect("guarded by 'is zero sized Vec' check upstream - non-empty Vec must have non-null capacity pointer")
        .cast::<MaybeUninit<u8>>();

    let len = NonZero::new(len).expect("guarded by 'is zero sized Vec' check upstream");

    let block_ptr = NonNull::new(Box::into_raw(Box::new(VecBlock::new(vec)))).expect("we just allocated it - it cannot possibly be null");

    // SAFETY: block_ptr must remain valid until the dynamic fns drop() is called. Yep, it does.
    // We only ever created shared references to the block state - it exists just to track the
    // reference count.
    let block_ref = unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) };

    // SAFETY: Block requires us to guarantee exclusive access. We actually cannot do that - this
    // memory block is shared and immutable, unlike many others! However, the good news is that this
    // requirement on Block exists to support mutation. As long as we never treat the block as
    // having mutable contents, we are fine with shared immutable access.
    unsafe { Block::new(capacity_ptr, len, block_ref) }
}

const BLOCK_REF_FNS: BlockRefVTable<VecBlock> = BlockRefVTable::from_trait();

/// Returns pieces of a `Vec<u8>` no greater than `BlockSize::MAX` in length.
struct VecBlockIterator {
    remaining: Vec<u8>,
    max_block_size: NonZero<BlockSize>,
}

impl VecBlockIterator {
    const fn new(vec: Vec<u8>, max_block_size: NonZero<BlockSize>) -> Self {
        Self {
            remaining: vec,
            max_block_size,
        }
    }
}

impl Iterator for VecBlockIterator {
    type Item = Vec<u8>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining.is_empty() {
            return None;
        }

        let bytes_to_take = split_block_length(self.remaining.len(), self.max_block_size);

        // split_off splits at the given index, returning everything after that index.
        // We want to take the first `bytes_to_take` bytes, so we split_off at that index
        // and swap - what we split off becomes `remaining`, and what's left is what we return.
        let keep = self.remaining.split_off(bytes_to_take);
        let take = mem::replace(&mut self.remaining, keep);

        Some(take)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let blocks_remaining = vector_block_count(self.remaining.len(), self.max_block_size);
        (blocks_remaining, Some(blocks_remaining))
    }
}

fn vector_block_count(remaining: usize, max_block_size: NonZero<BlockSize>) -> usize {
    remaining.div_ceil(max_block_size.get() as usize)
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_block_count_is_exact_at_the_maximum_block_boundary() {
        let maximum = BlockSize::MAX as usize;
        let max_cap = NonZero::<BlockSize>::MAX;
        assert_eq!(vector_block_count(0, max_cap), 0);
        assert_eq!(vector_block_count(maximum - 1, max_cap), 1);
        assert_eq!(vector_block_count(maximum, max_cap), 1);
        for (bytes, expected) in [
            maximum.checked_add(1).map(|bytes| (bytes, 2)),
            maximum.checked_mul(2).map(|bytes| (bytes, 2)),
            maximum
                .checked_mul(2)
                .and_then(|bytes| bytes.checked_add(1))
                .map(|bytes| (bytes, 3)),
        ]
        .into_iter()
        .flatten()
        {
            assert_eq!(vector_block_count(bytes, max_cap), expected);
        }
    }

    #[test]
    fn vec_state_balances_every_clone() {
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
    fn vec_block_iterator_reports_exact_remaining_count() {
        let block_size = NonZero::new(2).unwrap();
        let mut empty = VecBlockIterator::new(Vec::new(), block_size);
        assert_eq!(empty.size_hint(), (0, Some(0)));
        assert!(empty.next().is_none());
        assert_eq!(empty.size_hint(), (0, Some(0)));

        let mut single_block = VecBlockIterator::new(vec![1, 2], block_size);
        assert_eq!(single_block.size_hint(), (1, Some(1)));
        assert_eq!(single_block.next(), Some(vec![1, 2]));
        assert_eq!(single_block.size_hint(), (0, Some(0)));

        let mut multiple_blocks = VecBlockIterator::new(vec![1, 2, 3, 4, 5], block_size);
        assert_eq!(multiple_blocks.size_hint(), (3, Some(3)));
        assert_eq!(multiple_blocks.next(), Some(vec![1, 2]));
        assert_eq!(multiple_blocks.size_hint(), (2, Some(2)));
        assert_eq!(multiple_blocks.next(), Some(vec![3, 4]));
        assert_eq!(multiple_blocks.size_hint(), (1, Some(1)));
        assert_eq!(multiple_blocks.next(), Some(vec![5]));
        assert_eq!(multiple_blocks.size_hint(), (0, Some(0)));
        assert!(multiple_blocks.next().is_none());
        assert_eq!(multiple_blocks.size_hint(), (0, Some(0)));
    }

    #[test]
    fn vec_conversion_preserves_order_across_small_blocks() {
        let view = from_vec_with_max_block_size(b"abcdefghij".to_vec(), NonZero::new(3).unwrap());
        let lengths: Vec<_> = view.slices().map(|(slice, _)| slice.len()).collect();
        let reconstructed: Vec<_> = view.slices().flat_map(|(slice, _)| slice.iter()).copied().collect();

        assert_eq!(lengths, [3, 3, 3, 1]);
        assert_eq!(reconstructed, b"abcdefghij");
        assert_eq!(view.len(), reconstructed.len());
    }
}
