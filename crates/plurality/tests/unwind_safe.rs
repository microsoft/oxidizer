// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Static and behavioral unwind-safety contract tests.

#![allow(clippy::std_instead_of_core, reason = "test code")]

use core::alloc::Layout;
use core::cell::Cell;
use core::panic::{RefUnwindSafe, UnwindSafe};
use core::ptr::NonNull;
use std::panic::catch_unwind;

use allocator_api2::alloc::{Allocator, Global};
use plurality::{
    Alloc, Arc, Box, LocalAlloc, LocalBox, LocalMultiPool, LocalMultiPoolBuilder, LocalPool, LocalPoolBuilder, LocalRc, MultiPool,
    MultiPoolBuilder, Pool, PoolBuilder, Rc,
};
use static_assertions::assert_not_impl_any;

fn assert_unwind_safe<T: UnwindSafe>() {}
fn assert_ref_unwind_safe<T: RefUnwindSafe>() {}

#[derive(Clone, Default)]
struct InteriorMutableAllocator(Cell<()>);

// SAFETY: allocation and deallocation forward unchanged to `Global`.
unsafe impl Allocator for InteriorMutableAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded under the caller's `Allocator` contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[test]
fn unwind_safe_bounds_follow_ownership() {
    assert_unwind_safe::<Pool<u64>>();
    assert_ref_unwind_safe::<Pool<u64>>();
    // The pool does not expose values already allocated from it.
    assert_unwind_safe::<Pool<Cell<u64>>>();
    assert_ref_unwind_safe::<Pool<Cell<u64>>>();

    assert_unwind_safe::<Box<u64>>();
    assert_ref_unwind_safe::<Box<u64>>();
    assert_unwind_safe::<Arc<u64>>();
    assert_ref_unwind_safe::<Arc<u64>>();
    assert_unwind_safe::<Rc<u64>>();
    assert_ref_unwind_safe::<Rc<u64>>();
    assert_unwind_safe::<Alloc<'static, u64>>();
    assert_ref_unwind_safe::<Alloc<'static, u64>>();

    // Unique owners can carry interior-mutability types across a boundary,
    // but shared owners cannot because another owner could observe the state.
    assert_unwind_safe::<Box<Cell<u64>>>();
    assert_not_impl_any!(Box<Cell<u64>>: RefUnwindSafe);
    assert_unwind_safe::<Alloc<'static, Cell<u64>>>();
    assert_not_impl_any!(Alloc<'static, Cell<u64>>: RefUnwindSafe);
    assert_not_impl_any!(Arc<Cell<u64>>: UnwindSafe);
    assert_not_impl_any!(Arc<Cell<u64>>: RefUnwindSafe);
    assert_not_impl_any!(Rc<Cell<u64>>: UnwindSafe);
    assert_not_impl_any!(Rc<Cell<u64>>: RefUnwindSafe);

    // The allocator is shared by the pool and detached handles.
    assert_not_impl_any!(Pool<u64, InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(Pool<u64, InteriorMutableAllocator>: RefUnwindSafe);
    assert_not_impl_any!(Box<u64, InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(Box<u64, InteriorMutableAllocator>: RefUnwindSafe);

    assert_unwind_safe::<PoolBuilder<u64>>();
    assert_ref_unwind_safe::<PoolBuilder<u64>>();
    // The builder's function-pointer marker does not expose its payload.
    assert_unwind_safe::<PoolBuilder<Cell<u64>>>();
    assert_ref_unwind_safe::<PoolBuilder<Cell<u64>>>();
    assert_unwind_safe::<PoolBuilder<u64, InteriorMutableAllocator>>();
    assert_not_impl_any!(PoolBuilder<u64, InteriorMutableAllocator>: RefUnwindSafe);

    assert_unwind_safe::<MultiPool>();
    assert_ref_unwind_safe::<MultiPool>();
    assert_unwind_safe::<MultiPoolBuilder>();
    assert_ref_unwind_safe::<MultiPoolBuilder>();
    assert_not_impl_any!(MultiPool<InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(MultiPool<InteriorMutableAllocator>: RefUnwindSafe);
    assert_unwind_safe::<MultiPoolBuilder<InteriorMutableAllocator>>();
    assert_not_impl_any!(MultiPoolBuilder<InteriorMutableAllocator>: RefUnwindSafe);

    // `Alloc` cannot expose or access the pool allocator; its phantom pool
    // borrow carries only lifetime and thread-affinity constraints.
    assert_unwind_safe::<Alloc<'static, u64, InteriorMutableAllocator>>();
    assert_ref_unwind_safe::<Alloc<'static, u64, InteriorMutableAllocator>>();
}

#[test]
fn local_unwind_safe_bounds_follow_ownership_and_allocator_sharing() {
    assert_unwind_safe::<LocalPool<u64>>();
    assert_ref_unwind_safe::<LocalPool<u64>>();
    assert_unwind_safe::<LocalPool<Cell<u64>>>();
    assert_ref_unwind_safe::<LocalPool<Cell<u64>>>();
    assert_unwind_safe::<LocalPoolBuilder<u64>>();
    assert_ref_unwind_safe::<LocalPoolBuilder<u64>>();
    assert_unwind_safe::<LocalPoolBuilder<Cell<u64>>>();
    assert_ref_unwind_safe::<LocalPoolBuilder<Cell<u64>>>();
    assert_unwind_safe::<LocalMultiPool>();
    assert_ref_unwind_safe::<LocalMultiPool>();
    assert_unwind_safe::<LocalMultiPoolBuilder>();
    assert_ref_unwind_safe::<LocalMultiPoolBuilder>();

    assert_unwind_safe::<LocalBox<u64>>();
    assert_ref_unwind_safe::<LocalBox<u64>>();
    assert_unwind_safe::<LocalRc<u64>>();
    assert_ref_unwind_safe::<LocalRc<u64>>();
    assert_unwind_safe::<LocalAlloc<'static, u64>>();
    assert_ref_unwind_safe::<LocalAlloc<'static, u64>>();

    assert_unwind_safe::<LocalBox<Cell<u64>>>();
    assert_not_impl_any!(LocalBox<Cell<u64>>: RefUnwindSafe);
    assert_not_impl_any!(LocalRc<Cell<u64>>: UnwindSafe);
    assert_not_impl_any!(LocalRc<Cell<u64>>: RefUnwindSafe);
    assert_unwind_safe::<LocalAlloc<'static, Cell<u64>, Global>>();
    assert_not_impl_any!(LocalAlloc<'static, Cell<u64>, Global>: RefUnwindSafe);

    assert_not_impl_any!(LocalPool<u64, InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(LocalPool<u64, InteriorMutableAllocator>: RefUnwindSafe);
    assert_unwind_safe::<LocalPoolBuilder<u64, InteriorMutableAllocator>>();
    assert_not_impl_any!(LocalPoolBuilder<u64, InteriorMutableAllocator>: RefUnwindSafe);
    assert_not_impl_any!(LocalMultiPool<InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(LocalMultiPool<InteriorMutableAllocator>: RefUnwindSafe);
    assert_unwind_safe::<LocalMultiPoolBuilder<InteriorMutableAllocator>>();
    assert_not_impl_any!(LocalMultiPoolBuilder<InteriorMutableAllocator>: RefUnwindSafe);
    assert_not_impl_any!(LocalBox<u64, InteriorMutableAllocator>: UnwindSafe);
    assert_not_impl_any!(LocalBox<u64, InteriorMutableAllocator>: RefUnwindSafe);

    // The local borrowed handle carries no allocator reference.
    assert_unwind_safe::<LocalAlloc<'static, u64, InteriorMutableAllocator>>();
    assert_ref_unwind_safe::<LocalAlloc<'static, u64, InteriorMutableAllocator>>();
}

#[test]
fn pool_remains_usable_after_caught_allocation_panic() {
    let pool = Pool::<u64>::new();
    let result = catch_unwind(|| {
        let _ = pool.alloc_box_with(|| panic!("planned panic"));
    });

    assert!(result.is_err());
    assert_eq!(*pool.alloc(42), 42);
}
