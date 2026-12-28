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
use multitude::strings::{Drain, String};
#[cfg(feature = "utf16")]
use multitude::strings::{Utf16Drain, Utf16String};
use multitude::vec::{Drain as VecDrain, IntoIter as VecIntoIter, Splice as VecSplice, Vec as ArenaVec};
use multitude::{Alloc, Arc, Arena, ArenaBuilder, Box, Cow, LocalArena, LocalArenaBuilder, LocalBox, LocalCow, LocalRc, Rc};

fn assert_unwind_safe<T: UnwindSafe>() {}
fn assert_ref_unwind_safe<T: RefUnwindSafe>() {}

trait AmbiguousIfUnwindSafe<A> {
    fn probe() {}
}
impl<T: ?Sized> AmbiguousIfUnwindSafe<()> for T {}
impl<T: ?Sized + UnwindSafe> AmbiguousIfUnwindSafe<u8> for T {}
macro_rules! assert_not_unwind_safe {
    ($ty:ty) => {
        let _ = <$ty as AmbiguousIfUnwindSafe<_>>::probe;
    };
}

trait AmbiguousIfRefUnwindSafe<A> {
    fn probe() {}
}
impl<T: ?Sized> AmbiguousIfRefUnwindSafe<()> for T {}
impl<T: ?Sized + RefUnwindSafe> AmbiguousIfRefUnwindSafe<u8> for T {}
macro_rules! assert_not_ref_unwind_safe {
    ($ty:ty) => {
        let _ = <$ty as AmbiguousIfRefUnwindSafe<_>>::probe;
    };
}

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
    assert_unwind_safe::<Arena>();
    assert_ref_unwind_safe::<Arena>();
    assert_unwind_safe::<ArenaBuilder<Global>>();
    assert_ref_unwind_safe::<ArenaBuilder<Global>>();

    assert_unwind_safe::<Box<u64>>();
    assert_ref_unwind_safe::<Box<u64>>();
    assert_unwind_safe::<Arc<u64>>();
    assert_ref_unwind_safe::<Arc<u64>>();
    assert_unwind_safe::<Rc<u64>>();
    assert_ref_unwind_safe::<Rc<u64>>();
    assert_unwind_safe::<Cow<'static, str>>();
    assert_ref_unwind_safe::<Cow<'static, str>>();
    assert_unwind_safe::<Alloc<'static, u64>>();
    assert_ref_unwind_safe::<Alloc<'static, u64>>();

    // Unique owners can carry interior-mutability types across a boundary,
    // but shared owners cannot because another owner could observe the state.
    assert_unwind_safe::<Box<Cell<u64>>>();
    assert_not_ref_unwind_safe!(Box<Cell<u64>>);
    assert_unwind_safe::<Alloc<'static, Cell<u64>>>();
    assert_not_ref_unwind_safe!(Alloc<'static, Cell<u64>>);
    assert_not_unwind_safe!(Arc<Cell<u64>>);
    assert_not_ref_unwind_safe!(Arc<Cell<u64>>);
    assert_not_unwind_safe!(Rc<Cell<u64>>);
    assert_not_ref_unwind_safe!(Rc<Cell<u64>>);
    assert_not_unwind_safe!(Cow<'static, Cell<u64>>);
    assert_not_ref_unwind_safe!(Cow<'static, Cell<u64>>);

    // The allocator is shared by the arena and detached handles.
    assert_not_unwind_safe!(Arena<InteriorMutableAllocator>);
    assert_not_ref_unwind_safe!(Arena<InteriorMutableAllocator>);
    assert_unwind_safe::<ArenaBuilder<InteriorMutableAllocator>>();
    assert_not_ref_unwind_safe!(ArenaBuilder<InteriorMutableAllocator>);
    assert_not_unwind_safe!(Box<u64, InteriorMutableAllocator>);
    assert_not_ref_unwind_safe!(Box<u64, InteriorMutableAllocator>);

    assert_unwind_safe::<LocalArena>();
    assert_ref_unwind_safe::<LocalArena>();
    assert_unwind_safe::<LocalArenaBuilder<Global>>();
    assert_ref_unwind_safe::<LocalArenaBuilder<Global>>();
    assert_unwind_safe::<LocalBox<u64>>();
    assert_ref_unwind_safe::<LocalBox<u64>>();
    assert_unwind_safe::<LocalRc<u64>>();
    assert_ref_unwind_safe::<LocalRc<u64>>();
    assert_unwind_safe::<LocalCow<'static, str>>();
    assert_ref_unwind_safe::<LocalCow<'static, str>>();

    assert_unwind_safe::<LocalBox<Cell<u64>>>();
    assert_not_ref_unwind_safe!(LocalBox<Cell<u64>>);
    assert_not_unwind_safe!(LocalRc<Cell<u64>>);
    assert_not_ref_unwind_safe!(LocalRc<Cell<u64>>);
    assert_not_unwind_safe!(LocalCow<'static, Cell<u64>>);
    assert_not_ref_unwind_safe!(LocalCow<'static, Cell<u64>>);
    assert_not_unwind_safe!(LocalArena<InteriorMutableAllocator>);
    assert_not_ref_unwind_safe!(LocalArena<InteriorMutableAllocator>);
}

#[test]
fn string_and_drain_unwind_safety_contracts_are_stable() {
    assert_not_unwind_safe!(String<'static, Global>);
    assert_ref_unwind_safe::<String<'static, Global>>();
    assert_not_unwind_safe!(Drain<'static, 'static, Global>);
    assert_ref_unwind_safe::<Drain<'static, 'static, Global>>();

    #[cfg(feature = "utf16")]
    {
        assert_not_unwind_safe!(Utf16String<'static, Global>);
        assert_ref_unwind_safe::<Utf16String<'static, Global>>();
        assert_not_unwind_safe!(Utf16Drain<'static, 'static, Global>);
        assert_ref_unwind_safe::<Utf16Drain<'static, 'static, Global>>();
    }
}

#[test]
fn vector_and_iterator_unwind_safety_contracts_are_stable() {
    assert_not_unwind_safe!(ArenaVec<'static, u64, Global>);
    assert_ref_unwind_safe::<ArenaVec<'static, u64, Global>>();
    assert_not_unwind_safe!(VecIntoIter<'static, u64, Global>);
    assert_ref_unwind_safe::<VecIntoIter<'static, u64, Global>>();
    assert_not_unwind_safe!(VecDrain<'static, 'static, u64, Global>);
    assert_ref_unwind_safe::<VecDrain<'static, 'static, u64, Global>>();
    assert_not_unwind_safe!(VecSplice<'static, 'static, core::array::IntoIter<u64, 1>, Global>);
    assert_ref_unwind_safe::<VecSplice<'static, 'static, core::array::IntoIter<u64, 1>, Global>>();

    assert_not_ref_unwind_safe!(ArenaVec<'static, Cell<u64>, Global>);
    assert_not_ref_unwind_safe!(VecIntoIter<'static, Cell<u64>, Global>);
    assert_not_ref_unwind_safe!(VecDrain<'static, 'static, Cell<u64>, Global>);
    assert_not_ref_unwind_safe!(VecSplice<'static, 'static, core::array::IntoIter<Cell<u64>, 1>, Global>);

    assert_not_unwind_safe!(ArenaVec<'static, u64, InteriorMutableAllocator>);
    assert_not_ref_unwind_safe!(ArenaVec<'static, u64, InteriorMutableAllocator>);
    assert_not_unwind_safe!(VecIntoIter<'static, u64, InteriorMutableAllocator>);
    assert_not_ref_unwind_safe!(VecIntoIter<'static, u64, InteriorMutableAllocator>);
}

#[cfg(feature = "serde")]
#[test]
fn deserialize_seed_unwind_safety_is_independent_of_output() {
    use multitude::de::{DeserializeInSeed, LocalDeserializeInSeed};

    assert_unwind_safe::<DeserializeInSeed<'static, Cell<u8>, Global>>();
    assert_ref_unwind_safe::<DeserializeInSeed<'static, Cell<u8>, Global>>();
    assert_unwind_safe::<LocalDeserializeInSeed<'static, Cell<u8>, Global>>();
    assert_ref_unwind_safe::<LocalDeserializeInSeed<'static, Cell<u8>, Global>>();
}

#[cfg(feature = "bytemuck")]
#[test]
fn bytemuck_view_is_unwind_safe() {
    use multitude::bytemuck::{BytemuckView, LocalBytemuckView};

    assert_unwind_safe::<BytemuckView<'static, Global>>();
    assert_ref_unwind_safe::<BytemuckView<'static, Global>>();
    assert_unwind_safe::<LocalBytemuckView<'static, Global>>();
    assert_ref_unwind_safe::<LocalBytemuckView<'static, Global>>();
}

#[cfg(feature = "zerocopy")]
#[test]
fn zerocopy_view_is_unwind_safe() {
    use multitude::zerocopy::{LocalZerocopyView, ZerocopyView};

    assert_unwind_safe::<ZerocopyView<'static, Global>>();
    assert_ref_unwind_safe::<ZerocopyView<'static, Global>>();
    assert_unwind_safe::<LocalZerocopyView<'static, Global>>();
    assert_ref_unwind_safe::<LocalZerocopyView<'static, Global>>();
}

#[test]
fn arena_remains_usable_after_caught_allocation_panic() {
    let arena = Arena::new();
    let result = catch_unwind(|| {
        let _ = arena.alloc_box_with::<u64, _>(|| panic!("planned panic"));
    });

    assert!(result.is_err());
    assert_eq!(*arena.alloc(42), 42);
}
