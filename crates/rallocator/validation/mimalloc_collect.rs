// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native system validation for explicit Mimalloc collection.
//! See `docs/mimalloc-collection-validation.md` for the host contract.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
// This nonproduction executable runs separately through the native validation contract.
#![cfg_attr(coverage_nightly, coverage(off))]

#[cfg(any(windows, target_os = "linux"))]
fn main() {
    native::run();
    println!("Mimalloc native release validation passed.");
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() -> Result<(), &'static str> {
    Err("Mimalloc native release validation requires Windows or Linux")
}

#[cfg(any(windows, target_os = "linux"))]
mod native {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::ptr::NonNull;
    use std::sync::{Arc, Barrier};

    use rallocator::{Rallocator, backend, collect_mimalloc};

    #[global_allocator]
    static HARNESS: System = System;

    // SAFETY: Each data allocation returns to this backend and linked instance.
    static ALLOCATOR: Rallocator<backend::Mimalloc> = unsafe { Rallocator::new(backend::Mimalloc) };

    struct Allocation {
        address: usize,
        layout: Layout,
    }

    impl Allocation {
        fn new(layout: Layout) -> Self {
            assert_ne!(layout.size(), 0);
            // SAFETY: The layout is valid and nonzero.
            let pointer = unsafe { ALLOCATOR.alloc(layout) };
            let Some(pointer) = NonNull::new(pointer) else {
                std::alloc::handle_alloc_error(layout)
            };
            // SAFETY: This allocation exclusively owns every requested byte.
            unsafe { pointer.as_ptr().write_bytes(0x5a, layout.size()) };
            Self {
                address: pointer.as_ptr().expose_provenance(),
                layout,
            }
        }

        fn assert_intact(&self) {
            // SAFETY: This allocation still owns all initialized layout bytes.
            let bytes: &[u8] = unsafe { std::slice::from_raw_parts(std::ptr::with_exposed_provenance(self.address), self.layout.size()) };
            assert!(bytes.iter().all(|&byte| byte == 0x5a));
        }
    }

    impl Drop for Allocation {
        fn drop(&mut self) {
            // SAFETY: This owner retires the live allocation exactly once with its
            // original layout and allocator, including after transfer to a worker.
            unsafe { ALLOCATOR.dealloc(std::ptr::with_exposed_provenance_mut(self.address), self.layout) };
        }
    }

    #[cfg(windows)]
    fn has_backing(address: usize) -> bool {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};

        let mut info = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
        // SAFETY: VirtualQuery inspects the numeric address without reading the
        // allocation and writes to a correctly sized, writable information buffer.
        let written = unsafe {
            VirtualQuery(
                std::ptr::with_exposed_provenance(address),
                info.as_mut_ptr(),
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert_eq!(written, std::mem::size_of::<MEMORY_BASIC_INFORMATION>());
        // SAFETY: The successful query initialized the information structure.
        let info = unsafe { info.assume_init() };
        info.State == MEM_COMMIT
    }

    #[cfg(target_os = "linux")]
    fn has_backing(address: usize) -> bool {
        use std::fs::File;
        use std::os::unix::fs::FileExt;

        // SAFETY: sysconf reads the OS page-size constant and takes no pointers.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        assert!(page_size > 0, "sysconf(_SC_PAGESIZE) returned {page_size}");
        let page_size = usize::try_from(page_size).expect("the OS page size must fit usize");
        let offset = u64::try_from(address / page_size).expect("the page index must fit u64") * 8;
        let pagemap = File::open("/proc/self/pagemap").expect("the native test must be able to inspect its own pagemap");
        let mut entry = [0; 8];
        pagemap
            .read_exact_at(&mut entry, offset)
            .expect("pagemap must provide the complete sampled entry");
        // These private-anonymous pages retain backing while present or swapped.
        // Swapping must not impersonate the collector's actual discard.
        u64::from_ne_bytes(entry) & ((1_u64 << 63) | (1_u64 << 62)) != 0
    }

    fn backed_samples(addresses: &[usize]) -> usize {
        addresses.iter().filter(|&&address| has_backing(address)).count()
    }

    pub(super) fn run() {
        collect_mimalloc();
        let live = Allocation::new(Layout::from_size_align(64 * 1024, 16).expect("64 KiB with 16-byte alignment is a valid layout"));
        let burst_layout = Layout::from_size_align(1024 * 1024, 16).expect("1 MiB with 16-byte alignment is a valid layout");
        let barrier = Arc::new(Barrier::new(4));
        let workers: [_; 4] = std::array::from_fn(|_| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let blocks: Vec<_> = (0..32).map(|_| Allocation::new(burst_layout)).collect();
                let addresses: Vec<_> = blocks.iter().map(|block| block.address).collect();
                barrier.wait();
                drop(blocks);
                addresses
            })
        });
        let addresses: Vec<_> = workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("the burst worker must finish without a failed assertion"))
            .collect();
        let before = backed_samples(&addresses);
        std::thread::spawn(collect_mimalloc)
            .join()
            .expect("the heapless collector must finish without a failed assertion");
        let after = backed_samples(&addresses);
        assert!(before >= addresses.len() * 3 / 4, "burst fixture retained only {before} samples");
        assert!(after <= before / 2, "burst backing: {before} before collection, {after} after");
        live.assert_intact();

        let small_layout = Layout::from_size_align(1024, 16).expect("1 KiB with 16-byte alignment is a valid layout");
        let cached_blocks = || {
            let mut blocks = Vec::new();
            for _ in 0..12288 {
                let block = Allocation::new(small_layout);
                // Fill through the last 64-KiB page of a 2-MiB purge group.
                // An untouched tail would keep this page resident on THP-enabled Linux.
                let completes_group = block.address % (2 * 1024 * 1024) >= 2 * 1024 * 1024 - 64 * 1024;
                blocks.push(block);
                if blocks.len() >= 8192 && completes_group {
                    return Some(blocks);
                }
            }
            None
        };
        let blocks = cached_blocks().expect("cached-page fixture did not reach a complete purge group");
        let addresses: Vec<_> = blocks.iter().map(|block| block.address).collect();
        // The partially filled final page stays caller-owned until collection.
        let local_cached = *addresses.last().expect("the cache fixture contains at least 8192 blocks");
        drop(blocks);
        assert!(
            has_backing(local_cached),
            "caller-owned cache fixture lost backing before collection"
        );
        let before = backed_samples(&addresses);
        collect_mimalloc();
        let after = backed_samples(&addresses);
        assert!(after < before, "caller-owned backing: {before} before collection, {after} after");
        assert!(
            !has_backing(local_cached),
            "caller-owned cached page still has backing after collection"
        );
        live.assert_intact();

        let blocks = cached_blocks().expect("cached-page fixture did not reach a complete purge group");
        let addresses: Vec<_> = blocks.iter().map(|block| block.address).collect();
        let remote_cached = *addresses.last().expect("the cache fixture contains at least 8192 blocks");
        std::thread::spawn(move || drop(blocks))
            .join()
            .expect("the remote-free worker must finish without a failed assertion");
        assert!(
            has_backing(remote_cached),
            "remote-free cache fixture lost backing before collection"
        );
        let before = backed_samples(&addresses);
        collect_mimalloc();
        let after = backed_samples(&addresses);
        assert!(after < before, "remotely freed backing: {before} before collection, {after} after");
        assert!(
            !has_backing(remote_cached),
            "remotely freed caller-owned page still has backing after collection"
        );
        collect_mimalloc();
        collect_mimalloc();
        live.assert_intact();
    }
}
