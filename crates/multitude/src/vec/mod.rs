// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arena-backed growable vectors and the [`vec!`](macro@vec) macro.
//!
//! [`Vec`] stores elements through an [`Arena`](crate::Arena). [`LocalVec`] is
//! the vector entry point for a single-threaded [`LocalArena`](crate::LocalArena).
//
// Keep both vector families aligned with the parity checklist in
// `docs/IMPLEMENTATION.md`.
//!
//! [`Vec`] provides the familiar growable-array operations while obtaining its
//! storage from an [`Arena`](crate::Arena). Create one with
//! [`Arena::alloc_vec`](crate::Arena::alloc_vec), collect an iterator with
//! [`CollectIn`], or use [`vec!`](macro@vec). The vector borrows its arena, so
//! it cannot outlive the arena or overlap a mutable arena reset.
//!
//! Growth first attempts to extend the most recent bump allocation in place.
//! Otherwise it reserves a larger arena region and moves live elements there;
//! the abandoned region is reclaimed with its chunk or when the arena is
//! reset. Consuming freeze operations can turn eligible buffers into
//! [`crate::Box`], [`crate::Rc`], or [`crate::Arc`] slices without copying.
//! Element destructors still run when the vector or its consuming iterator is
//! dropped.
//!
//! Capacity growth can panic when allocation fails. Fallible `try_*` methods
//! return [`crate::AllocError`] and preserve the documented state of their
//! inputs. Indexing, insertion, draining, and splicing use the same index and
//! range rules as [`std::vec::Vec`].
//!
//! # Example
//!
//! ```
//! use multitude::Arena;
//! use multitude::vec::{CollectIn as _, Vec};
//!
//! let arena = Arena::new();
//! let mut values = multitude::vec::vec![in &arena; 1, 2, 3];
//! values.push(4);
//! assert_eq!(values.as_slice(), &[1, 2, 3, 4]);
//!
//! let squares: Vec<i32> = (1..=3).map(|value| value * value).collect_in(&arena);
//! assert_eq!(squares.as_slice(), &[1, 4, 9]);
//! ```

#[cfg(test)]
mod capacity_tests {
    use core::mem;

    use crate::Arena;
    use crate::internal::constants::buffer_freezable;

    #[test]
    fn local_growth_preserves_exact_capacity_and_the_current_chunk() {
        #[repr(align(32768))]
        struct Wide {
            _value: u8,
        }

        assert!(!buffer_freezable::<Wide>());
        let arena = Arena::builder().max_normal_alloc(60 * 1024).build();
        arena.refill(60 * 1024).unwrap();
        let marker = arena.alloc(1_u8);
        let next = core::ptr::from_ref(&*marker).addr() + 1;
        let expected = (next + mem::align_of::<Wide>() - 1) & !(mem::align_of::<Wide>() - 1);
        let chunk = arena.current().chunk_ptr();
        assert!(chunk.is_some());
        let mut values = arena.alloc_vec::<Wide>();
        values.try_grow_to(1).unwrap();
        assert_eq!(values.capacity(), 1);
        assert!(!values.buf.has_freeze_prefix());
        assert_eq!(values.as_ptr().addr(), expected);
        assert_eq!(arena.current().chunk_ptr(), chunk);
    }

    #[test]
    fn vector_iterator_lower_bound_reserves_exact_target() {
        let arena = Arena::new();
        let mut owned = arena.alloc_vec::<u8>();
        owned.extend([1, 2, 3, 4, 5]);
        assert_eq!(owned.buf.cap(), 5);
        assert_eq!(owned.as_slice(), &[1, 2, 3, 4, 5]);
        let mut borrowed = arena.alloc_vec::<u8>();
        borrowed.extend([1_u8, 2, 3, 4, 5].iter());
        assert_eq!(borrowed.buf.cap(), 5);
        assert_eq!(borrowed.as_slice(), &[1, 2, 3, 4, 5]);
        let mut checked = arena.alloc_vec::<u8>();
        checked.try_extend_from_slice([1, 2, 3, 4, 5]).unwrap();
        assert_eq!(checked.buf.cap(), 5);
        assert_eq!(checked.as_slice(), &[1, 2, 3, 4, 5]);
    }

    #[cfg(any(test, feature = "stats"))]
    #[test]
    fn vector_reclaim_exact_capacity_and_failure_state() {
        let arena = Arena::builder().with_capacity(4096).build();
        let mut values = arena.alloc_vec_with_capacity::<u64>(8);
        values.extend_from_slice([1, 2, 3]);
        let before = arena.current().wasted_tail_for_stats();
        assert!(!values.reclaim_capacity_tail(8));
        assert!(!values.reclaim_capacity_tail(9));
        assert_eq!(values.capacity(), 8);
        assert_eq!(arena.current().wasted_tail_for_stats(), before);
        assert!(values.reclaim_capacity_tail(5));
        assert_eq!(values.capacity(), 5);
        assert_eq!(
            arena.current().wasted_tail_for_stats(),
            before + u32::try_from(3 * mem::size_of::<u64>()).unwrap()
        );
        assert_eq!(values.as_slice(), &[1, 2, 3]);
        let _ = arena.alloc(7_u8);
        let before = arena.current().wasted_tail_for_stats();
        assert!(!values.reclaim_capacity_tail(3));
        assert_eq!(values.capacity(), 5);
        assert_eq!(arena.current().wasted_tail_for_stats(), before);
        assert_eq!(values.as_slice(), &[1, 2, 3]);

        let mut zero = arena.alloc_vec::<()>();
        zero.push(());
        assert!(!zero.reclaim_capacity_tail(0));
        assert_eq!(zero.capacity(), usize::MAX);
        assert_eq!(zero.len(), 1);

        let small = Arena::builder().max_normal_alloc(4096).build();
        let mut oversized = small.alloc_vec_with_capacity::<u8>(8192);
        oversized.extend_from_slice([4, 5]);
        let before = small.current().wasted_tail_for_stats();
        assert!(!oversized.reclaim_capacity_tail(2));
        assert_eq!(oversized.capacity(), 8192);
        assert_eq!(oversized.as_slice(), &[4, 5]);
        assert_eq!(small.current().wasted_tail_for_stats(), before);
    }
}

mod basic;
mod capacity;
mod collect_in;
mod drain;
mod freeze;
mod from_in;
mod from_iterator_in;
mod into_iter;
mod local;
mod mutate;
mod splice;
mod storage;
mod traits;
mod vec_macro;

pub use collect_in::{CollectIn, LocalCollectIn};
pub use drain::Drain;
pub use from_iterator_in::{FromIteratorIn, LocalFromIteratorIn};
pub use into_iter::IntoIter;
pub use local::{LocalDrain, LocalIntoIter, LocalSplice, LocalVec};
pub use splice::Splice;
pub use storage::Vec;

#[doc(inline)]
pub use crate::__multitude_vec as vec;
