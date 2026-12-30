// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Allocates a new memory block of the given length from the Rust global allocator.
#[must_use]
pub(crate) fn allocate(len: NonZero<BlockSize>) -> Block {
    // This becomes the state retained by every generated block reference.
    let block_ptr = new_block(len);

    // SAFETY: `new_block` allocated and initialized `block_ptr`.
    let block = unsafe { block_ptr.as_ref() };

    // SAFETY: The dynamic block functions retain `block_ptr` until the last `BlockRef` is
    // dropped.
    let block_ref = unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) };

    // SAFETY: This call exclusively owns the new allocation and its first reference.
    unsafe { Block::new(block.ptr, block.len, block_ref) }
}

/// Owns a global-allocator reservation and its shared reference count.
#[derive(Debug)]
struct StdAllocBlock {
    /// Retains the writable byte reservation owned by this block.
    ptr: NonNull<MaybeUninit<u8>>,
    /// Preserves the allocator layout needed during final release.
    len: NonZero<BlockSize>,
    /// Coordinates reference ownership and final reclamation across threads.
    ref_count: AtomicUsize,
}

// SAFETY: The allocation and length are immutable after construction. Every dropping owner
// releases its preceding accesses, and the final owner acquires them before deallocation.
unsafe impl BlockRefDynamic for StdAllocBlock {
    type State = Self;

    fn clone(state_ptr: NonNull<Self::State>) -> NonNull<Self::State> {
        // SAFETY: A live owned reference supplies `state_ptr`, and the shared state remains
        // alive until every reference is dropped.
        let state = unsafe { state_ptr.as_ref() };

        // Relaxed is sufficient because incrementing ownership does not publish mutable state.
        state.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

        state_ptr
    }

    fn drop(state_ptr: NonNull<Self::State>) {
        // SAFETY: A live owned reference supplies `state_ptr`.
        let state = unsafe { state_ptr.as_ref() };

        // Every owner releases its preceding accesses. This also forms the sequence that the
        // final owner acquires before freeing the shared allocation.
        if state.ref_count.fetch_sub(1, atomic::Ordering::Release) != 1 {
            return;
        }

        // The acquire synchronizes with earlier release decrements through the reference-count
        // modification order, so all owners' prior accesses happen before deallocation.
        final_owner_fence(atomic::Ordering::Acquire);

        // SAFETY: `ptr` uses the byte-array layout recorded in this state.
        unsafe { dealloc(state.ptr.as_ptr().cast(), byte_array_layout(state.len)) };

        // SAFETY: `state_ptr` uses the allocator layout recorded for `StdAllocBlock`.
        unsafe {
            dealloc(state_ptr.as_ptr().cast(), BLOCK_LAYOUT);
        }
    }
}

const BLOCK_REF_FNS: BlockRefVTable<StdAllocBlock> = BlockRefVTable::from_trait();

/// Returns the global-allocator layout for a byte array.
fn byte_array_layout(len: NonZero<BlockSize>) -> Layout {
    Layout::array::<u8>(len.get() as usize).expect("the layout of a byte array can always be determined")
}

// SAFETY: Rust's compiler-generated size and alignment define a valid layout for this type.
const BLOCK_LAYOUT: Layout = unsafe {
    Layout::from_size_align_unchecked(
        ::std::mem::size_of::<StdAllocBlock>(),
        ::std::mem::align_of::<StdAllocBlock>(),
    )
};

/// Allocates and initializes block state and its byte array.
fn new_block(len: NonZero<BlockSize>) -> NonNull<StdAllocBlock> {
    // SAFETY: `len` is nonzero and therefore defines a valid nonzero byte-array layout.
    let capacity_ptr = NonNull::new(unsafe { alloc(byte_array_layout(len)) })
        .expect("we do not intend to handle failed allocations - they are fatal")
        .cast::<MaybeUninit<u8>>();

    // SAFETY: `BLOCK_LAYOUT` describes the storage required by `StdAllocBlock`.
    let block_ptr = NonNull::new(unsafe { alloc(BLOCK_LAYOUT) })
        .expect("we do not intend to handle failed allocations - they are fatal")
        .cast::<StdAllocBlock>();

    let block = StdAllocBlock {
        ptr: capacity_ptr,
        len,
        ref_count: AtomicUsize::new(1),
    };

    // SAFETY: `block_ptr` points to sufficient, aligned, exclusive storage for this value.
    unsafe { block_ptr.write(block) };

    block_ptr
}
