// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! System fixtures for bytesbuf integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

/// Defines a caller-owned test block against the caller's memory API.
#[macro_export]
macro_rules! define_test_memory_block {
    ($memory:path) => {
        use ::std::alloc::{Layout, alloc, dealloc};
        use ::std::mem::MaybeUninit;
        use ::std::num::NonZero;
        use ::std::pin::Pin;
        use ::std::ptr::{self, NonNull};
        use ::std::sync::atomic::{self, AtomicUsize};
        use $memory::{Block, BlockMeta, BlockRef, BlockRefDynamic, BlockRefDynamicWithMeta, BlockRefVTable, BlockSize};

        /// Supplies caller-owned storage and metadata for block-reference tests.
        pub(crate) struct TestMemoryBlock {
            /// Points to the writable byte allocation that the caller retains.
            capacity_ptr: NonNull<MaybeUninit<u8>>,
            /// Records the allocation length needed when the caller drops the block.
            len: NonZero<BlockSize>,
            /// Supplies optional metadata for tests that exercise metadata-bearing references.
            meta: Option<::std::boxed::Box<dyn BlockMeta>>,
            /// Tracks outstanding references so tests can assert ownership transitions.
            ref_count: AtomicUsize,
        }

        impl TestMemoryBlock {
            /// Creates storage retained by the caller until all block references are dropped.
            ///
            /// # Safety
            ///
            /// The caller must keep the returned block alive until every [`BlockRef`] created
            /// from it is dropped.
            pub(crate) unsafe fn new(len: NonZero<BlockSize>, meta: Option<::std::boxed::Box<dyn BlockMeta>>) -> Self {
                // SAFETY: NonZero guarantees a valid byte-array layout.
                let capacity_ptr = NonNull::new(unsafe { alloc(byte_array_layout(len)) })
                    .expect("we do not intend to handle failed allocations - they are fatal")
                    .cast::<MaybeUninit<u8>>();

                Self {
                    capacity_ptr,
                    len,
                    meta,
                    ref_count: AtomicUsize::new(0),
                }
            }

            /// Creates a reference to this caller-owned allocation.
            pub(crate) fn to_block_ref(self: Pin<&Self>) -> BlockRef {
                let function_table = if self.meta.is_some() {
                    &BLOCK_WITHOUT_MEMORY_FNS_WITH_META
                } else {
                    &BLOCK_WITHOUT_MEMORY_FNS
                };

                // Relaxed is sufficient because this increment only transfers ownership and
                // does not publish access to the allocation.
                self.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

                let state_ptr = NonNull::from(self.get_ref());

                // SAFETY: The caller must retain this block until the returned reference is
                // dropped. The API only creates shared references to the state.
                unsafe { BlockRef::new(state_ptr, function_table) }
            }

            /// Transfers exclusive access to the byte capacity into a block.
            ///
            /// # Safety
            ///
            /// The caller may perform this operation only once for the block lifetime because
            /// the returned block owns access to its byte capacity.
            pub(crate) unsafe fn to_block(self: Pin<&Self>) -> Block {
                // SAFETY: The caller supplies the ownership precondition documented above.
                unsafe { Block::new(self.capacity_ptr, self.len, self.to_block_ref()) }
            }

            /// Returns the number of live references to this caller-owned allocation.
            pub(crate) fn ref_count(&self) -> usize {
                self.ref_count.load(atomic::Ordering::Relaxed)
            }
        }

        impl ::std::ops::Drop for TestMemoryBlock {
            fn drop(&mut self) {
                // SAFETY: The allocation and `len` both come from `new`, so this layout matches
                // the allocation layout.
                unsafe {
                    dealloc(self.capacity_ptr.as_ptr().cast(), byte_array_layout(self.len));
                }
            }
        }

        // SAFETY: The state remains immutable except for its atomic reference count. The caller
        // must retain the state for the lifetime of every returned reference.
        unsafe impl BlockRefDynamic for TestMemoryBlock {
            type State = Self;

            fn clone(state_ptr: NonNull<Self::State>) -> NonNull<Self::State> {
                // SAFETY: A live owned reference supplies this pointer, and the API never creates
                // an exclusive reference to the state.
                let state = unsafe { state_ptr.as_ref() };

                // Relaxed is sufficient because cloning only transfers ownership.
                state.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

                state_ptr
            }

            fn drop(state_ptr: NonNull<Self::State>) {
                // SAFETY: A live owned reference supplies this pointer, and the API never creates
                // an exclusive reference to the state.
                let state = unsafe { state_ptr.as_ref() };

                // Release publishes this owner's preceding accesses. This fixture is caller-owned,
                // so reference destruction does not reclaim storage.
                state.ref_count.fetch_sub(1, atomic::Ordering::Release);
            }
        }

        // SAFETY: Metadata is immutable while references exist and the caller retains its state
        // for the lifetime of every returned reference.
        unsafe impl BlockRefDynamicWithMeta for TestMemoryBlock {
            fn meta(state_ptr: NonNull<Self::State>) -> NonNull<dyn BlockMeta> {
                // SAFETY: A live owned reference supplies this pointer, and metadata is immutable.
                let state = unsafe { state_ptr.as_ref() };
                let as_ref_box = state
                    .meta
                    .as_ref()
                    .expect("meta must be set if using with-meta function table");
                let as_any: &dyn BlockMeta = as_ref_box.as_ref();

                NonNull::new(ptr::from_ref(as_any).cast_mut()).expect("field of non-null is non-null")
            }
        }

        /// Returns the allocation layout for `len` bytes.
        fn byte_array_layout(len: NonZero<BlockSize>) -> Layout {
            Layout::array::<u8>(len.get() as usize).expect("the layout of a byte array can always be determined")
        }

        /// Supplies dynamic-reference operations for blocks without metadata.
        const BLOCK_WITHOUT_MEMORY_FNS: BlockRefVTable<TestMemoryBlock> = BlockRefVTable::from_trait();
        /// Supplies dynamic-reference operations and metadata access for annotated blocks.
        const BLOCK_WITHOUT_MEMORY_FNS_WITH_META: BlockRefVTable<TestMemoryBlock> = BlockRefVTable::from_trait_with_meta();
    };
}

/// Defines a memory provider with caller-controlled block boundaries.
#[macro_export]
macro_rules! define_test_memory {
    () => {
        mod test_memory {
            use ::bytesbuf::BytesBuf;
            use ::bytesbuf::mem::{BlockSize, Memory};
            use ::std::num::NonZero;

            /// Controls test allocation sizes without enabling `bytesbuf`'s `std` feature.
            #[derive(Debug, Default)]
            pub(crate) struct TestMemory {
                /// Selects a fixed block boundary when a test needs a controlled layout.
                block_size: Option<NonZero<BlockSize>>,
            }

            impl TestMemory {
                /// Creates a provider that uses blocks up to [`BlockSize::MAX`].
                pub(crate) fn new() -> Self {
                    Self::default()
                }

                /// Creates a provider that reserves complete blocks of `block_size`.
                pub(crate) const fn with_block_size(block_size: NonZero<BlockSize>) -> Self {
                    Self {
                        block_size: Some(block_size),
                    }
                }

                /// Keeps the final fixed-size block whole so tests can control segment boundaries.
                pub(crate) fn reserve(&self, min_bytes: usize) -> BytesBuf {
                    let mut remaining = min_bytes;
                    let blocks = ::std::iter::from_fn(|| {
                        NonZero::new(remaining)?;
                        let len = self
                            .block_size
                            .map_or_else(|| remaining.min(BlockSize::MAX as usize), |size| size.get() as usize);
                        remaining = remaining.saturating_sub(len);
                        Some(std_alloc_block::allocate(
                            NonZero::new(BlockSize::try_from(len).expect("generated block length fits BlockSize"))
                                .expect("reservation blocks are nonzero"),
                        ))
                    });
                    BytesBuf::from_blocks(blocks)
                }
            }

            impl Memory for TestMemory {
                fn reserve(&self, min_bytes: usize) -> BytesBuf {
                    self.reserve(min_bytes)
                }
            }

            mod std_alloc_block {
                use ::bytesbuf::mem::{Block, BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
                use ::std::alloc::{Layout, alloc, dealloc};
                use ::std::mem::MaybeUninit;
                use ::std::num::NonZero;
                use ::std::ptr::NonNull;
                use ::std::sync::atomic::{self, AtomicUsize, fence as final_owner_fence};

                include!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/src/mem/testing/std_alloc_block_impl.rs"
                ));
            }
        }
    };
}

#[cfg(all(not(miri), any(target_os = "linux", target_os = "windows")))]
mod system_memory;

#[cfg(all(not(miri), any(target_os = "linux", target_os = "windows")))]
pub use system_memory::system_memory;
