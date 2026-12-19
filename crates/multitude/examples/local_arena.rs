// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates the thread-affine `LocalArena` family.
//!
//! `LocalArena` avoids atomic chunk and cache bookkeeping and marks its arena,
//! builder, collections, and handles as neither `Send` nor `Sync`. Use it for
//! work that stays on one thread and can reset storage in place after borrowed
//! handles end.

use core::alloc::Layout;
use core::cell::{Cell, RefCell};
use core::ptr::NonNull;
use std::rc::Rc;

use allocator_api2::alloc::{AllocError, Allocator, Global};
use multitude::{LocalArena, LocalBox, LocalRc};

/// Live allocation totals observed by the thread-local example allocator.
#[derive(Clone, Copy, Debug, Default)]
struct AllocationState {
    allocations: usize,
    bytes: usize,
}

/// A !Send + !Sync allocator backed by `Rc<Cell<_>>` thread-local counters.
#[derive(Clone, Default)]
struct TrackingAllocator {
    state: Rc<Cell<AllocationState>>,
}

impl TrackingAllocator {
    /// Returns the current allocation totals.
    fn state(&self) -> AllocationState {
        self.state.get()
    }
}

// SAFETY: Allocation and deallocation forward unchanged to `Global`. The
// `Rc<Cell<_>>` state is shared only by clones confined to the current thread.
unsafe impl Allocator for TrackingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let allocation = Global.allocate(layout)?;
        let state = self.state.get();
        self.state.set(AllocationState {
            allocations: state.allocations + 1,
            bytes: state.bytes + layout.size(),
        });
        Ok(allocation)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The pointer and layout are forwarded under the allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
        let state = self.state.get();
        self.state.set(AllocationState {
            allocations: state.allocations - 1,
            bytes: state.bytes - layout.size(),
        });
    }
}

fn main() {
    let allocator = TrackingAllocator::default();
    let state = allocator.clone();

    let (boxed, shared) = {
        let mut arena = LocalArena::new_in(allocator);
        {
            let mut values = arena.alloc_vec::<u32>();
            values.extend([2, 3, 5, 7]);
            let mut text = arena.alloc_string();
            text.push_str("local storage");

            assert_eq!(values.as_slice(), &[2, 3, 5, 7]);
            assert_eq!(text.as_str(), "local storage");
        }

        let boxed: LocalBox<Rc<RefCell<Vec<u32>>>, TrackingAllocator> = arena.alloc_box(Rc::new(RefCell::new(Vec::from([11, 13]))));
        let shared: LocalRc<Rc<RefCell<String>>, TrackingAllocator> = arena.alloc_rc(Rc::new(RefCell::new(String::from("kept"))));

        arena.reset();
        (boxed, shared)
    };

    // The unique and shared handles keep their backing chunk alive after both
    // reset and arena drop. Their Rc<RefCell<_>> payloads are intentionally
    // thread-affine.
    boxed.borrow_mut().push(17);
    shared.borrow_mut().push_str(" alive");
    assert_eq!(&*boxed.borrow(), &[11, 13, 17]);
    assert_eq!(&*shared.borrow(), "kept alive");
    assert!(state.state().allocations > 0);

    drop(boxed);
    drop(shared);
    assert_eq!(state.state().allocations, 0);
    assert_eq!(state.state().bytes, 0);
}
