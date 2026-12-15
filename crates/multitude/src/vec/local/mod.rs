// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::must_use_candidate,
    clippy::return_self_not_must_use,
    reason = "the LocalVec API mirrors the established Vec collection surface"
)]

//! LocalArena-backed growable vectors and the [`vec!`](macro@vec) macro.
//!
//! [`LocalVec`] is the vector entry point for [`LocalArena`](crate::LocalArena).
//! This module keeps the local family aligned with [`crate::vec`].
//!
//! Create one with [`LocalArena::alloc_vec`](crate::LocalArena::alloc_vec),
//! collect an iterator with [`LocalCollectIn`](crate::vec::LocalCollectIn), or
//! use [`vec!`](macro@vec). The vector borrows
//! its arena, so it cannot outlive the arena or overlap a mutable arena reset.
//!
//! Growth first attempts to extend the most recent bump allocation in place.
//! Otherwise it reserves a larger arena region and moves live elements there;
//! the abandoned region is reclaimed with its chunk or when the arena is
//! reset. Consuming freeze operations can turn eligible buffers into
//! [`crate::LocalBox`] or [`crate::LocalRc`] slices without copying.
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
//! use multitude::LocalArena;
//! use multitude::vec::{LocalCollectIn as _, LocalVec};
//!
//! let arena = LocalArena::new();
//! let mut values = multitude::vec::vec![in &arena; 1, 2, 3];
//! values.push(4);
//! assert_eq!(values.as_slice(), &[1, 2, 3, 4]);
//!
//! let squares: LocalVec<i32> = (1..=3).map(|value| value * value).collect_in(&arena);
//! assert_eq!(squares.as_slice(), &[1, 4, 9]);
//! ```

mod basic;
mod drain;
mod freeze;
mod from_in;
mod into_iter;
mod mutate;
mod splice;
mod storage;
mod traits;

pub use drain::LocalDrain;
pub use into_iter::LocalIntoIter;
pub use splice::LocalSplice;
pub use storage::LocalVec;
