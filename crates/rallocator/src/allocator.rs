// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::{AllocError, Allocator, GlobalAlloc, Layout};
use std::num::NonZeroUsize;
use std::ptr::NonNull;

use seismograph::recorder::event::EventClass;

use crate::backend::{Backend, Mimalloc, Snmalloc, System};

/// A stateless allocator handle.
///
/// Use [`rallocator!`](crate::rallocator) to install the global allocator, or
/// pass a handle such as [`Rallocator::snmalloc()`] to `std::alloc::Allocator`
/// consumers (for example `BytesBuf::new_in(Rallocator::snmalloc())`).
///
/// Handles with the same backend share allocator state. Return each allocation
/// to the backend that created it.
///
/// For platform and deployment requirements, see [`rallocator!`](crate::rallocator).
#[derive(Clone, Copy, Debug)]
pub struct Rallocator<B: Backend = System> {
    backend: B,
}

impl Rallocator<Snmalloc> {
    /// Returns a handle backed by the Rust `snmalloc` allocator.
    ///
    /// Implements [`std::alloc::Allocator`], [`Clone`], and [`Copy`], allowing
    /// `snmalloc`-backed buffers even when the process global allocator is
    /// [`std::alloc::System`].
    #[must_use]
    pub const fn snmalloc() -> Self {
        Self { backend: Snmalloc }
    }
}

impl Rallocator<Mimalloc> {
    /// Returns a handle backed by the Rust `mimalloc` allocator.
    ///
    /// Implements [`std::alloc::Allocator`], [`Clone`], and [`Copy`], allowing
    /// `mimalloc`-backed buffers even when the process global allocator is
    /// [`std::alloc::System`].
    #[must_use]
    pub const fn mimalloc() -> Self {
        Self { backend: Mimalloc }
    }
}

impl Rallocator<System> {
    /// Returns a handle backed by the system allocator.
    #[must_use]
    pub const fn system() -> Self {
        Self { backend: System }
    }
}

impl<B: Backend> Rallocator<B> {
    /// Internal constructor for [`rallocator!`](crate::rallocator).
    ///
    /// # Safety
    ///
    /// Every allocation must return to the same backend and linked allocator
    /// copy that created it. That copy must remain loaded until all its
    /// allocations are retired. Mixing backends or independently linked copies
    /// can cause invalid memory access.
    ///
    /// Direct construction requires an explicit unsafe call:
    ///
    /// ```compile_fail,E0133
    /// use rallocator::{Rallocator, backend};
    ///
    /// let allocator = Rallocator::new(backend::Snmalloc);
    /// ```
    ///
    /// Safe default construction is unavailable:
    ///
    /// ```compile_fail,E0599
    /// use rallocator::{Rallocator, backend};
    ///
    /// let allocator = Rallocator::<backend::Snmalloc>::default();
    /// ```
    #[doc(hidden)]
    pub const unsafe fn new(backend: B) -> Self {
        Self { backend }
    }

    #[inline]
    unsafe fn allocate_raw<const ZEROED: bool>(&self, layout: Layout) -> *mut u8 {
        if seismograph::recorder::is_enabled(EventClass::Allocation) {
            // SAFETY: GlobalAlloc supplied the valid nonzero layout.
            return unsafe { self.allocate_recorded::<ZEROED>(layout) };
        }
        // SAFETY: The layout meets the backend's allocation contract.
        unsafe { self.backend.allocate::<ZEROED>(layout) }
    }

    // Keep recorder and publication state out of the diagnostics-off fast paths.
    #[inline(never)]
    unsafe fn allocate_recorded<const ZEROED: bool>(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid nonzero allocation layout.
        let pointer = unsafe { self.backend.allocate::<ZEROED>(layout) };
        if !pointer.is_null() {
            crate::recording::emit(pointer, layout.size(), layout.align(), false);
            self.backend.publish_state();
        }
        pointer
    }

    #[inline(never)]
    unsafe fn deallocate_recorded(&self, pointer: *mut u8, layout: Layout) {
        crate::recording::emit(pointer, layout.size(), layout.align(), true);
        // SAFETY: Recording finishes before the backend can make this live block reusable.
        unsafe { self.backend.deallocate(pointer, layout) };
        self.backend.publish_state();
    }

    #[inline(never)]
    unsafe fn reallocate_recorded(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let record = |replacement| crate::recording::resize(pointer, replacement, layout.size(), new_size, layout.align());
        // SAFETY: The caller supplies a valid resize. Recording only observes the block addresses.
        unsafe { self.backend.reallocate_recorded(pointer, layout, new_size, record) }
    }
}

// SAFETY: The sealed backend implementations return disjoint, aligned blocks
// and preserve GlobalAlloc's failure, resizing, and cross-thread free contracts.
// The synchronous allocation recording helpers in crate::recording must not
// unwind across GlobalAlloc.
unsafe impl<B: Backend> GlobalAlloc for Rallocator<B> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: GlobalAlloc supplies a valid, nonzero allocation layout.
        unsafe { self.allocate_raw::<false>(layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: GlobalAlloc supplies a valid, nonzero allocation layout.
        unsafe { self.allocate_raw::<true>(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if seismograph::recorder::is_enabled(EventClass::Allocation) {
            // SAFETY: GlobalAlloc transfers a live block for its exact layout.
            return unsafe { self.deallocate_recorded(ptr, layout) };
        }
        // SAFETY: GlobalAlloc transfers a live allocation from this backend
        // with its exact layout, and it is retired once.
        unsafe { self.backend.deallocate(ptr, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if seismograph::recorder::is_enabled(EventClass::Allocation) {
            // SAFETY: GlobalAlloc supplies the same live-block resize contract.
            return unsafe { self.reallocate_recorded(ptr, layout, new_size) };
        }
        // SAFETY: GlobalAlloc supplies a live allocation from this backend,
        // its exact layout, and a valid nonzero resize request.
        unsafe { self.backend.reallocate(ptr, layout, new_size) }
    }
}

#[inline]
fn dangling_slice(layout: Layout) -> NonNull<[u8]> {
    let align = NonZeroUsize::new(layout.align()).expect("Layout alignment is always a nonzero power of two");
    NonNull::slice_from_raw_parts(NonNull::without_provenance(align), 0)
}

// SAFETY: `Rallocator<B>` is a stateless handle to a single process-wide backend
// whose `GlobalAlloc` implementation returns disjoint, properly aligned memory
// blocks and supports cross-thread frees. Cloned handles share the exact same
// backend and remain valid for all allocations made through any clone.
unsafe impl<B: Backend> Allocator for Rallocator<B> {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(dangling_slice(layout));
        }
        // SAFETY: `layout.size() > 0` satisfies `GlobalAlloc::alloc`.
        let ptr = unsafe { GlobalAlloc::alloc(self, layout) };
        NonNull::new(ptr)
            .map(|ptr| NonNull::slice_from_raw_parts(ptr, layout.size()))
            .ok_or(AllocError)
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(dangling_slice(layout));
        }
        // SAFETY: `layout.size() > 0` satisfies `GlobalAlloc::alloc_zeroed`.
        let ptr = unsafe { GlobalAlloc::alloc_zeroed(self, layout) };
        NonNull::new(ptr)
            .map(|ptr| NonNull::slice_from_raw_parts(ptr, layout.size()))
            .ok_or(AllocError)
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            // SAFETY: The caller transfers a live nonzero allocation matching `layout`.
            unsafe { GlobalAlloc::dealloc(self, ptr.as_ptr(), layout) };
        }
    }

    #[inline]
    unsafe fn grow(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() >= old_layout.size());
        if old_layout.size() == 0 {
            return self.allocate(new_layout);
        }
        if old_layout.align() == new_layout.align() {
            // SAFETY: Both layouts are nonzero with identical alignment.
            let resized = unsafe { GlobalAlloc::realloc(self, ptr.as_ptr(), old_layout, new_layout.size()) };
            return NonNull::new(resized)
                .map(|p| NonNull::slice_from_raw_parts(p, new_layout.size()))
                .ok_or(AllocError);
        }
        // Alignment changed: allocate a fresh block, copy, and release the old one.
        let new_ptr = self.allocate(new_layout)?;
        // SAFETY: Old and new blocks are disjoint and cover `old_layout.size()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr().cast::<u8>(), old_layout.size());
        }
        // SAFETY: `ptr` was live for `old_layout` and its bytes were copied out.
        unsafe { GlobalAlloc::dealloc(self, ptr.as_ptr(), old_layout) };
        Ok(new_ptr)
    }

    #[inline]
    unsafe fn grow_zeroed(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() >= old_layout.size());
        if old_layout.size() == 0 {
            return self.allocate_zeroed(new_layout);
        }
        // SAFETY: Caller upholds `Allocator::grow` preconditions.
        let new_ptr = unsafe { self.grow(ptr, old_layout, new_layout) }?;
        let extra = new_layout.size() - old_layout.size();
        if extra > 0 {
            // SAFETY: `old_layout.size() <= new_layout.size()` is within the allocation.
            let tail = unsafe { new_ptr.as_ptr().cast::<u8>().add(old_layout.size()) };
            // SAFETY: `tail` owns `extra` writable bytes within `new_ptr`.
            unsafe { tail.write_bytes(0, extra) };
        }
        Ok(new_ptr)
    }

    #[inline]
    unsafe fn shrink(&self, ptr: NonNull<u8>, old_layout: Layout, new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() <= old_layout.size());
        if new_layout.size() == 0 {
            if old_layout.size() != 0 {
                // SAFETY: Caller transfers the live old allocation.
                unsafe { GlobalAlloc::dealloc(self, ptr.as_ptr(), old_layout) };
            }
            return Ok(dangling_slice(new_layout));
        }
        if old_layout.align() == new_layout.align() {
            // SAFETY: Both layouts are nonzero with identical alignment.
            let resized = unsafe { GlobalAlloc::realloc(self, ptr.as_ptr(), old_layout, new_layout.size()) };
            return NonNull::new(resized)
                .map(|p| NonNull::slice_from_raw_parts(p, new_layout.size()))
                .ok_or(AllocError);
        }
        // Alignment changed: allocate a fresh block, copy the retained prefix, and release the old block.
        let new_ptr = self.allocate(new_layout)?;
        // SAFETY: Old and new blocks are disjoint and cover `new_layout.size()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(ptr.as_ptr(), new_ptr.as_ptr().cast::<u8>(), new_layout.size());
        }
        // SAFETY: `ptr` was live for `old_layout` and is retired once.
        unsafe { GlobalAlloc::dealloc(self, ptr.as_ptr(), old_layout) };
        Ok(new_ptr)
    }
}

#[cfg(test)]
mod tests {
    use std::alloc::System;
    use std::cell::Cell;

    use super::*;
    use crate::backend::sealed::Operations;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Phase {
        Initial,
        Prepared,
        Recorded,
        Released,
        Published,
    }

    struct Probe<'a>(&'a Cell<Phase>);

    impl Backend for Probe<'_> {}

    // SAFETY: The fixture uses System blocks and keeps both buffers live through
    // preparation. Its phase checks enforce recording before retirement.
    unsafe impl Operations for Probe<'_> {
        unsafe fn allocate<const ZEROED: bool>(&self, layout: Layout) -> *mut u8 {
            if ZEROED {
                // SAFETY: The caller supplies a valid allocation layout.
                unsafe { System.alloc_zeroed(layout) }
            } else {
                // SAFETY: The caller supplies a valid allocation layout.
                unsafe { System.alloc(layout) }
            }
        }

        unsafe fn deallocate(&self, ptr: *mut u8, layout: Layout) {
            assert_eq!(self.0.get(), Phase::Recorded);
            self.0.set(Phase::Released);
            // SAFETY: The probe exclusively owns this block from System.
            unsafe { System.dealloc(ptr, layout) };
        }

        unsafe fn reallocate(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            // SAFETY: This probe uses System for the complete live-block contract.
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn prepare_reallocation(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
                return std::ptr::null_mut();
            };
            // SAFETY: The checked nonzero layout creates separate live storage.
            let replacement = unsafe { System.alloc(new_layout) };
            assert!(!replacement.is_null());
            // SAFETY: Both owned blocks remain disjoint and cover the copy bound.
            unsafe { std::ptr::copy_nonoverlapping(ptr, replacement, layout.size().min(new_size)) };
            self.0.set(Phase::Prepared);
            replacement
        }

        fn publish_state(&self) {
            assert_eq!(self.0.get(), Phase::Released);
            self.0.set(Phase::Published);
        }
    }

    #[test]
    fn system_resize_preparation_rejects_alignment_overflow_without_retiring_the_block() {
        let layout = Layout::new::<u64>();
        // SAFETY: The layout has nonzero size.
        let ptr = unsafe { System.alloc(layout) };
        assert!(!ptr.is_null());
        // SAFETY: The allocation owns at least one writable byte.
        unsafe { ptr.write(0x5a) };

        // SAFETY: This private preparation step accepts a nonzero size and checks
        // the replacement layout. Rounding isize::MAX up to u64 alignment exceeds it.
        let replacement = unsafe { crate::backend::System.prepare_reallocation(ptr, layout, isize::MAX as usize) };
        assert!(replacement.is_null());
        // SAFETY: Failed preparation leaves the initialized byte live.
        assert_eq!(unsafe { ptr.read() }, 0x5a);
        // SAFETY: The original System allocation still has its original layout.
        unsafe { System.dealloc(ptr, layout) };
    }

    #[test]
    fn resize_record_is_emitted_before_old_storage_becomes_reusable() {
        let phase = Cell::new(Phase::Initial);
        // SAFETY: This fixture owns both blocks and keeps its System-backed probe alive.
        let allocator = unsafe { Rallocator::new(Probe(&phase)) };
        let layout = Layout::from_size_align(64, 16).unwrap();
        // SAFETY: The probe receives the valid nonzero layout.
        let old = unsafe { allocator.backend.allocate::<false>(layout) };
        assert!(!old.is_null());
        // SAFETY: The old allocation exclusively owns the full requested range.
        unsafe { old.write_bytes(0x5a, layout.size()) };
        let record = |new: *mut u8| {
            assert_eq!(phase.get(), Phase::Prepared);
            // SAFETY: Preparation must keep the original live until recording finishes.
            assert_eq!(unsafe { old.read() }, 0x5a);
            // SAFETY: Preparation copied the initialized prefix into the new block.
            assert_eq!(unsafe { new.read() }, 0x5a);
            phase.set(Phase::Recorded);
        };

        // SAFETY: The fixture transfers its live old block for this valid resize.
        let new = unsafe { allocator.backend.reallocate_recorded(old, layout, 128, record) };

        assert_ne!(old, new);
        assert_eq!(phase.get(), Phase::Published);
        // SAFETY: The successful probe resize transfers this System-backed replacement.
        unsafe { System.dealloc(new, Layout::from_size_align(128, 16).unwrap()) };
    }

    #[test]
    fn allocator_trait_handles_zero_sized_and_alignment_changes() {
        for alloc in [
            (Rallocator::snmalloc().allocate(Layout::from_size_align(64, 8).unwrap()), true),
            (Rallocator::mimalloc().allocate(Layout::from_size_align(64, 8).unwrap()), false),
        ] {
            let _ = alloc;
        }
        let sn = Rallocator::snmalloc();
        let sn_copy = sn;
        let zero = sn.allocate(Layout::from_size_align(0, 16).unwrap()).unwrap();
        assert_eq!(zero.len(), 0);
        // SAFETY: `zero` came from `sn` with zero-sized layout.
        unsafe { sn_copy.deallocate(zero.cast(), Layout::from_size_align(0, 16).unwrap()) };

        let l1 = Layout::from_size_align(48, 8).unwrap();
        let l2 = Layout::from_size_align(256, 64).unwrap();
        let l3 = Layout::from_size_align(32, 16).unwrap();
        let p1 = sn.allocate(l1).unwrap();
        // SAFETY: `p1` owns 48 writable bytes.
        unsafe { p1.as_ptr().cast::<u8>().write_bytes(0xAB, 48) };
        // SAFETY: `p1` came from `sn` with `l1`; `l2` is larger with higher alignment.
        let p2 = unsafe { sn.grow_zeroed(p1.cast(), l1, l2) }.unwrap();
        assert_eq!(p2.as_ptr().cast::<u8>().addr() % 64, 0);
        // SAFETY: `p2` owns 256 initialized bytes (48 copied + 208 zeroed).
        let bytes = unsafe { std::slice::from_raw_parts(p2.as_ptr().cast::<u8>(), 256) };
        assert!(bytes[..48].iter().all(|&b| b == 0xAB));
        assert!(bytes[48..].iter().all(|&b| b == 0));
        // SAFETY: `p2` came from `sn` with `l2`; `l3` is smaller with different alignment.
        let p3 = unsafe { sn.shrink(p2.cast(), l2, l3) }.unwrap();
        // SAFETY: `p3` owns 32 preserved bytes.
        let shrunk = unsafe { std::slice::from_raw_parts(p3.as_ptr().cast::<u8>(), 32) };
        assert!(shrunk.iter().all(|&b| b == 0xAB));
        // SAFETY: `p3` came from `sn` with `l3`.
        unsafe { sn.deallocate(p3.cast(), l3) };
    }
}
