// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native release observations use a separate executable so other allocator
//! tests cannot reuse the sampled addresses. The harness uses System.

#![cfg(any(windows, target_os = "linux"))]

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
    let mut state = 0_u8;
    // SAFETY: Supported Linux targets use 4-KiB pages. mincore inspects one
    // aligned numeric address without reading it and writes one residency byte.
    let result = unsafe { libc::mincore(std::ptr::with_exposed_provenance_mut(address & !4095), 4096, &raw mut state) };
    assert_eq!(result, 0, "mincore failed: {}", std::io::Error::last_os_error());
    state & 1 != 0
}

fn backed_samples(addresses: &[usize]) -> usize {
    addresses.iter().filter(|&&address| has_backing(address)).count()
}

#[test]
fn releases_burst_local_and_remote_frees_without_invalidating_live_data() {
    collect_mimalloc();
    let live = Allocation::new(Layout::from_size_align(64 * 1024, 16).unwrap());
    let burst_layout = Layout::from_size_align(1024 * 1024, 16).unwrap();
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
    let addresses: Vec<_> = workers.into_iter().flat_map(|worker| worker.join().unwrap()).collect();
    let before = backed_samples(&addresses);
    collect_mimalloc();
    let after = backed_samples(&addresses);
    assert!(before >= addresses.len() * 3 / 4, "burst fixture retained only {before} samples");
    assert!(after <= before / 2, "burst backing: {before} before collection, {after} after");
    live.assert_intact();

    let small_layout = Layout::from_size_align(1024, 16).unwrap();
    let cached_blocks = || {
        let mut blocks = Vec::new();
        for _ in 0..12288 {
            let block = Allocation::new(small_layout);
            // Fill through the last 64-KiB page of a 2-MiB purge group.
            // An untouched tail would keep this page resident on THP-enabled Linux.
            let completes_group = block.address % (2 * 1024 * 1024) >= 2 * 1024 * 1024 - 64 * 1024;
            blocks.push(block);
            if blocks.len() >= 8192 && completes_group {
                return blocks;
            }
        }
        panic!("cached-page fixture did not reach a complete purge group");
    };
    let blocks = cached_blocks();
    let addresses: Vec<_> = blocks.iter().map(|block| block.address).collect();
    // The partially filled final page stays caller-owned until collection.
    let local_cached = *addresses.last().unwrap();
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

    let blocks = cached_blocks();
    let addresses: Vec<_> = blocks.iter().map(|block| block.address).collect();
    let remote_cached = *addresses.last().unwrap();
    std::thread::spawn(move || drop(blocks)).join().unwrap();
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
