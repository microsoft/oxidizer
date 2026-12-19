// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! System fixtures for bytesbuf integration tests.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]
#![expect(missing_docs, reason = "private test utility")]

#[macro_export]
macro_rules! define_test_memory {
    () => {
        mod test_memory {
            use ::bytesbuf::BytesBuf;
            use ::bytesbuf::mem::{BlockSize, Memory};
            use ::std::num::NonZero;

            mod std_alloc_block {
                use ::bytesbuf::mem::{Block, BlockRef, BlockRefDynamic, BlockRefVTable, BlockSize};
                use ::std::alloc::{Layout, alloc, dealloc};
                use ::std::mem::MaybeUninit;
                use ::std::num::NonZero;
                use ::std::ptr::NonNull;
                use ::std::sync::atomic::{self, AtomicUsize};

                /// Allocates a new memory block of the given length from the Rust global allocator.
                #[must_use]
                pub(crate) fn allocate(len: NonZero<BlockSize>) -> Block {
                    // This will become the inner state behind the BlockRef instances.
                    let block_ptr = new_block(len);

                    // SAFETY: `new_block` allocated and initialized `block_ptr`.
                    let block = unsafe { block_ptr.as_ref() };

                    // SAFETY: The dynamic block functions retain `block_ptr` until the last
                    // `BlockRef` is dropped.
                    let block_ref = unsafe { BlockRef::new(block_ptr, &BLOCK_REF_FNS) };

                    // SAFETY: A newly allocated block and its first `BlockRef` are exclusively
                    // owned by this call.
                    unsafe { Block::new(block.ptr, block.len, block_ref) }
                }

                /// Represents an allocation from the Rust global allocator for test memory.
                #[derive(Debug)]
                struct StdAllocBlock {
                    ptr: NonNull<MaybeUninit<u8>>,
                    len: NonZero<BlockSize>,
                    ref_count: AtomicUsize,
                }

                // SAFETY: The state is immutable after initialization, except for its atomic
                // reference count. The acquisition fence synchronizes the final access with
                // the release on the last reference.
                unsafe impl BlockRefDynamic for StdAllocBlock {
                    type State = Self;

                    fn clone(state_ptr: NonNull<Self::State>) -> NonNull<Self::State> {
                        // SAFETY: The caller provides a live state pointer. The state remains
                        // valid because the returned reference shares its allocation.
                        let state = unsafe { state_ptr.as_ref() };

                        // Relaxed because incrementing the reference count does not synchronize
                        // access to any other state.
                        state.ref_count.fetch_add(1, atomic::Ordering::Relaxed);

                        state_ptr
                    }

                    fn drop(state_ptr: NonNull<Self::State>) {
                        // SAFETY: The caller provides a live state pointer for this owned
                        // reference.
                        let state = unsafe { state_ptr.as_ref() };

                        // Release because the last owner publishes all previous state access
                        // before deallocating the shared block.
                        if state.ref_count.fetch_sub(1, atomic::Ordering::Release) != 1 {
                            return;
                        }

                        // Ensure the final owner observes state access published by other owners
                        // before deallocation.
                        atomic::fence(atomic::Ordering::Acquire);

                        // SAFETY: `ptr` uses the layout created for the byte array.
                        unsafe { dealloc(state.ptr.as_ptr().cast(), byte_array_layout(state.len)) };

                        // SAFETY: `state_ptr` uses the global-allocator layout for this type.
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

                // SAFETY: The source type determines valid size and alignment values.
                const BLOCK_LAYOUT: Layout = unsafe {
                    Layout::from_size_align_unchecked(
                        ::std::mem::size_of::<StdAllocBlock>(),
                        ::std::mem::align_of::<StdAllocBlock>(),
                    )
                };

                /// Allocates and initializes block state and its byte array.
                fn new_block(len: NonZero<BlockSize>) -> NonNull<StdAllocBlock> {
                    // SAFETY: `len` is nonzero, and a byte array has a valid allocator layout.
                    let capacity_ptr = NonNull::new(unsafe { alloc(byte_array_layout(len)) })
                        .expect("we do not intend to handle failed allocations - they are fatal")
                        .cast::<MaybeUninit<u8>>();

                    // SAFETY: `BLOCK_LAYOUT` is the valid layout for `StdAllocBlock`.
                    let block_ptr = NonNull::new(unsafe { alloc(BLOCK_LAYOUT) })
                        .expect("we do not intend to handle failed allocations - they are fatal")
                        .cast::<StdAllocBlock>();

                    let block = StdAllocBlock {
                        ptr: capacity_ptr,
                        len,
                        ref_count: AtomicUsize::new(1),
                    };

                    // SAFETY: `block_ptr` points to sufficient aligned storage and is unaliased.
                    unsafe { block_ptr.write(block) };

                    block_ptr
                }
            }

            /// Controls test allocation sizes without enabling `bytesbuf`'s `std` feature.
            #[derive(Debug, Default)]
            pub(crate) struct TestMemory {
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
        }
    };
}

#[cfg(all(not(miri), target_os = "linux"))]
#[cfg_attr(coverage_nightly, coverage(off))] // Test utility function, not meant to be covered
#[must_use]
#[expect(
    clippy::missing_panics_doc,
    reason = "the host-memory probe fails the test when the platform query fails"
)]
pub fn system_memory() -> usize {
    use std::mem::MaybeUninit;

    let mut sys_info: MaybeUninit<libc::sysinfo> = MaybeUninit::uninit();

    // SAFETY: Call sysinfo syscall with a valid pointer.
    let return_code = unsafe { libc::sysinfo(sys_info.as_mut_ptr()) };

    assert!(return_code == 0, "sysinfo syscall failed with return code {return_code}");

    // SAFETY: sysinfo syscall initialized the structure.
    let sys_info = unsafe { sys_info.assume_init() };

    // On Linux, sysinfo memory amounts are expressed in units of `mem_unit` bytes, not bytes.
    // Kernels use a larger unit to represent memory on systems where the byte count would not
    // fit into the field, so we must scale by `mem_unit` to recover the true byte count. A
    // reported unit of zero means "assume one byte" (legacy behavior before the field existed).
    let mem_unit = usize::try_from(sys_info.mem_unit).expect("mem_unit exceeds usize").max(1);

    usize::try_from(sys_info.totalram)
        .expect("total memory exceeds usize")
        .checked_mul(mem_unit)
        .expect("total memory in bytes overflows usize")
}

#[cfg(all(not(miri), target_os = "windows"))]
#[cfg_attr(coverage_nightly, coverage(off))] // Test utility function, not meant to be covered
#[must_use]
#[expect(
    clippy::missing_panics_doc,
    reason = "the host-memory probe fails the test when the platform query fails"
)]
#[expect(clippy::panic, reason = "the host-memory probe cannot satisfy its contract after a failed syscall")]
pub fn system_memory() -> usize {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut mem_status_ex = MEMORYSTATUSEX {
        dwLength: u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).expect("MEMORYSTATUSEX size exceeds u32"),
        ..Default::default()
    };

    // SAFETY: GlobalMemoryStatusEx syscall with a valid pointer.
    let return_value = unsafe { GlobalMemoryStatusEx(&raw mut mem_status_ex) };

    if return_value == 0 {
        use windows_sys::Win32::Foundation::GetLastError;

        // SAFETY: GetLastError is always safe to call.
        let error = unsafe { GetLastError() };
        panic!("GlobalMemoryStatusEx syscall failed: {error}");
    } else {
        usize::try_from(mem_status_ex.ullTotalPhys).expect("total memory exceeds usize")
    }
}
