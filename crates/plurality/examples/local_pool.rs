// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread-confined pools with `!Send` payloads and bookkeeping.
//!
//! `LocalPool` and `LocalMultiPool` are statically `!Send + !Sync`. They
//! accept allocators without `Send + Sync` bounds and replace crate-owned
//! atomics and synchronization with `Cell` bookkeeping. `Pool` can hold the
//! same `!Send` payloads; choose `Local*` when the pool must stay on one thread
//! and you want to avoid the crate-owned atomic bookkeeping.
//!
//! Run with `cargo run --example local_pool`.

use std::alloc::Layout;
use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;

use allocator_api2::alloc::{AllocError, Allocator, Global};
use plurality::{LocalAlloc, LocalBox, LocalMultiPool, LocalPool, LocalRc};

#[derive(Clone, Default)]
struct LocalAllocator {
    allocations: Rc<Cell<usize>>,
}

// SAFETY: allocation results, deallocation inputs, and layouts pass through to
// `Global` unchanged. The local counter only observes successful calls.
unsafe impl Allocator for LocalAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let allocation = Global.allocate(layout)?;
        self.allocations.set(self.allocations.get() + 1);
        Ok(allocation)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: `ptr` and `layout` come from `Global::allocate` unchanged.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

fn main() {
    let allocator = LocalAllocator::default();
    let pool = LocalPool::builder().chunk_size(8).allocator(allocator.clone()).build();

    let state = Rc::new(RefCell::new(vec!["ready"]));
    let unique: LocalBox<_, LocalAllocator> = pool.alloc_box(Rc::clone(&state));
    let shared: LocalRc<_, LocalAllocator> = pool.alloc_rc(Rc::clone(&state));
    let shared_clone = shared.clone();

    {
        let borrowed: LocalAlloc<'_, _, LocalAllocator> = pool.alloc(Rc::clone(&state));
        borrowed.borrow_mut().push("scoped");
    }

    drop(pool);

    unique.borrow_mut().push("detached");
    assert_eq!(*shared_clone.borrow(), ["ready", "scoped", "detached"]);
    assert_eq!(allocator.allocations.get(), 1);
    drop((unique, shared, shared_clone));

    let mixed = LocalMultiPool::builder().chunk_size(4).allocator(allocator).build();
    let label = mixed.alloc_box(String::from("local"));
    let flag = mixed.alloc_rc(true);
    assert_eq!(&*label, "local");
    assert!(*flag);
    assert_eq!(mixed.layouts(), 2);
}
