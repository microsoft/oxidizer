// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![no_std]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/plurality/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/plurality/favicon.ico")]

//! A growable, fixed-slot object pool that hands out thin smart pointers.
//!
//! A [`Pool<T>`] allocates `T` values from reusable slots and returns
//! single-pointer-wide smart pointers that deref to `&T`. It grows on demand and
//! never moves a value once allocated, so the pointers stay valid until they are
//! dropped. The handle types cover owned vs. shared and bound vs. `'static`:
//!
//! - [`Box<T>`] — unique owner, `Send` when `T: Send` and `A: Send + Sync`, may
//!   outlive the pool.
//! - [`Alloc<'pool, T>`] — unique owner that borrows the pool; allocation and
//!   reclamation skip pool-reference updates, but it is `!Send` and cannot
//!   outlive the pool.
//! - [`Arc<T>`] — shared, atomically reference-counted, `Send + Sync` when
//!   `T: Send + Sync` and `A: Send + Sync`.
//! - [`Rc<T>`] — shared, non-atomically reference-counted, `!Send` (cheaper
//!   clone/drop than [`Arc`] for single-threaded sharing).
//!
//! Every handle derefs to `&T`. [`Alloc`] always gives `&mut T` because it is a
//! unique pool-borrowed owner. [`Box`] gives `&mut T` when `T: Unpin`. Dropping
//! the last handle to an allocation runs `T`'s destructor and returns the slot
//! to the pool.
//!
//! A [`MultiPool`] moves the element type from the pool to each allocation, so
//! one pool object backs values of many types. It creates an internal layout
//! pool for each distinct slot shape it sees and routes each value to the pool
//! serving that shape, so a value occupies exactly the space a pool dedicated
//! to its type would give it, while handing out the same handles with the same
//! guarantees.
//!
//! Use [`Pool<T>`] for a working set that repeatedly allocates one value type,
//! and [`MultiPool`] for heterogeneous recycled values. Both flavors suit
//! stable-address data structures and workloads that need a capacity limit.
//! Slots are reused without a chunk-allocation call. `max_chunks` bounds a
//! [`Pool<T>`] or one [`MultiPool`] layout pool; bounding aggregate
//! [`MultiPool`] growth also requires `max_layouts`, and total memory depends
//! on the layouts and effective chunk sizes. Prefer a general allocator for
//! long-lived values or an arena when values can all be reclaimed together.
//! Borrowed [`Alloc`] and [`LocalAlloc`] handles still occupy slots. A
//! positive availability result does not guarantee that another allocation
//! will succeed; the allocation operation is the authoritative check.
//!
//! # Pool variants
//!
//! | Capability | `Pool` / `MultiPool` | `LocalPool` / `LocalMultiPool` |
//! |---|---|---|
//! | Thread affinity | Pool may move if its allocator is `Send`; value transfer depends on the handle | Pool and handles stay on one thread |
//! | Can outlive the pool | `Box`, `Rc`, `Arc` | `LocalBox`, `LocalRc` |
//! | Borrows the pool | `Alloc` | `LocalAlloc` |
//! | Pool bookkeeping | Supports cross-thread reclamation of eligible detached handles | No crate-owned atomic bookkeeping; reclamation stays local |
//! | Construction bounds | `Pool`: `Allocator`; `MultiPool`: `Allocator + Clone` | `LocalPool`: `Allocator`; `LocalMultiPool`: `Allocator + Clone` |
//!
//! Detached handles may outlive their pool; a borrowed handle cannot. Local
//! `len` counts live detached allocations (a cloned `LocalRc` does not increase
//! the count, and `LocalAlloc` is excluded), `is_empty` tests whether `len` is
//! zero, and `available` reports allocated capacity minus `len`. A live
//! `LocalAlloc` still occupies a slot, so a positive `available` result does
//! not guarantee that another allocation can fit. Attempt the allocation and
//! handle any error when capacity matters.
#![cfg_attr(
    any(test, feature = "stats"),
    doc = " [`PoolStats`] instead reports cumulative chunks and bytes, including chunks grown for `LocalAlloc`."
)]
#![cfg_attr(
    not(any(test, feature = "stats")),
    doc = " With the `stats` feature, cumulative chunk and byte accounting is available through `PoolStats`, including chunks grown for `LocalAlloc`."
)]
//!
//! # Performance
//!
//! See [`PERF.md`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/docs/PERF.md)
//! for measured wall-clock numbers: the cost of each handle type, the cost of
//! serving many types from one pool, a churn workload against the system
//! allocator, and head-to-head comparisons with the other Rust pooling crates.
//!
//! # Concurrency model
//!
//! [`Pool<T>`] is `Send + !Sync`: allocating takes `&Pool`, so exactly one
//! thread allocates at a time (the whole pool can still be *moved* between
//! threads). The `Send` handles ([`Box`]/[`Arc`]) may be dropped from any thread;
//! the `!Send` handles ([`Alloc`]/[`Rc`]) stay on their thread.
//!
//! Moving a pool is independent of moving its values: [`Pool<T>`] is `Send`
//! when the allocator is, whatever `T` is, because a pool owns no values and
//! offers no way to reach one. Thread mobility for values is carried entirely
//! by the handles. [`MultiPool`] follows the same rule, which is what lets one
//! pool hold values of types with different thread affinities at once.
//!
//! Serving several threads from one pool is ordinary: wrap it in a `Mutex` and
//! keep only allocation inside the critical section. Dropping a detachable
//! handle ([`Box`]/[`Arc`]/[`Rc`]) needs no lock, so reclamation runs unlocked
//! and in parallel. [`Alloc`] is the exception: it borrows the pool, so the
//! guard must outlive it.
//!
//! # Memory allocation
//!
//! The pool allocates chunks from the supplied allocator and retains them until
//! teardown.
//!
//! # Pinning
//!
//! Ordinary allocations do not require `A: 'static`, nor does
//! [`core::pin::Pin::new`] when it wraps an existing owner whose target is
//! [`Unpin`].
//!
//! Plurality's pinned operations require `A: 'static`: [`Box::into_pin`],
//! `From<Box<T, A>> for Pin<Box<T, A>>`, [`Box::as_pin_mut`],
//! [`Box::assume_init_pin`], [`LocalBox::into_pin`],
//! `From<LocalBox<T, A>> for Pin<LocalBox<T, A>>`, [`LocalBox::as_pin_mut`],
//! [`LocalBox::assume_init_pin`], [`Arc::unsize_pin`], [`Rc::unsize_pin`],
//! [`LocalRc::unsize_pin`], and the pinned allocation methods on [`Pool`],
//! [`LocalPool`], [`MultiPool`], and [`LocalMultiPool`]. A detachable owner
//! carries a pool claim. Forgetting that owner permanently leaks its slot and
//! pool claim, retaining `PoolInner`, its stored allocator instance (or a
//! layout pool's cloned allocator in a multi pool), and the chunks even after
//! the pool and every other handle are dropped. This keeps the storage valid
//! if `T::drop` has not run, as guaranteed by the
//! [`Allocator`](allocator_api2::alloc::Allocator) contract. The `'static` bound
//! excludes allocator types with shorter-lived borrows, which could otherwise
//! reclaim storage while the claim remains. It does not require the pool or
//! allocator value to be global.
//!
//! # Cargo features
//!
//! - **`std`** *(enabled by default)* — integrates with the standard library
//!   through [`allocator-api2`]'s `std` feature. The crate is otherwise
//!   `no_std` (it needs only [`alloc`]); disable default features to build for
//!   a `no_std` target.
//! - **`stats`** *(disabled by default)* — enables the `PoolStats` type and the
//!   `stats()` method on every pool variant. The accounting counters are
//!   compiled in only when this feature is active, so leaving it off avoids
//!   tracking overhead and its counter costs.
//!
//! [`allocator-api2`]: https://crates.io/crates/allocator-api2
//!
//! # Type erasure
//!
//! [`Box<T>`], [`LocalBox<T>`], [`Arc<T>`], [`Rc<T>`], and [`LocalRc<T>`] are
//! generic over `T: ?Sized`, so they can hold an unsized value — a trait object
//! or a slice — while the value stays in its pool slot. A sized handle is
//! converted with [`Box::unsize`] / [`LocalBox::unsize`] / [`Arc::unsize`] /
//! [`Rc::unsize`] / [`LocalRc::unsize`], which take a compiler-checked
//! [`Coercion`](https://docs.rs/plurality/latest/plurality/struct.Coercion.html)
//! token:
//!
//! ```
//! trait Value {
//!     fn value(&self) -> u32;
//! }
//!
//! impl Value for u32 {
//!     fn value(&self) -> u32 {
//!         *self
//!     }
//! }
//!
//! use plurality::{Box, Pool, coerce};
//!
//! let pool = Pool::<u32>::new();
//! let b = pool.alloc_box(7u32);
//! let erased = Box::unsize(b, coerce!(dyn Value));
//! assert_eq!(erased.value(), 7);
//! ```
//!
//! A sized handle stays exactly one pointer wide; the unsized forms carry the
//! extra pointer metadata (vtable or length) just like [`alloc::boxed::Box`], and
//! reclaim the slot from the value's runtime size and alignment on drop.
//!
//! # Examples
//!
//! ```
//! use plurality::Pool;
//!
//! let pool = Pool::<u32>::builder().chunk_size(64).build();
//!
//! // Unique, mutable ownership.
//! let mut a = pool.alloc_box(1);
//! *a += 10;
//! assert_eq!(*a, 11);
//!
//! // Shared ownership.
//! let b = pool.alloc_arc(2);
//! let b2 = b.clone();
//! assert_eq!(*b2, 2);
//! ```
//!
//! Bounding capacity and handling exhaustion without panicking:
//!
//! ```
//! use plurality::Pool;
//!
//! let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();
//! let _held = pool.alloc_box(1);
//! // The single slot is taken, so this reports failure instead of panicking.
//! assert!(pool.try_alloc_box(2).is_err());
//! ```
//!
//! A thread-confined pool accepts `!Send` state and detached handles can keep
//! that state after the pool drops:
//!
//! ```
//! # extern crate alloc;
//! use alloc::rc::Rc;
//! use core::cell::RefCell;
//!
//! use plurality::LocalPool;
//!
//! let pool = LocalPool::new();
//! let value = pool.alloc_rc(Rc::new(RefCell::new(1)));
//! let surviving_clone = value.clone();
//! drop(pool);
//! *surviving_clone.borrow_mut() = 2;
//! assert_eq!(*value.borrow(), 2);
//! ```
//!
//! Runnable programs covering larger scenarios:
//!
//! - [`pool_basic`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_basic.rs): The handle flavors, address stability, and slot reuse.
//! - [`pool_across_threads`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_across_threads.rs): Sharing a pool through a `Mutex` and reclaiming slots from worker threads.
//! - [`multi_pool_basic`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_basic.rs): Values of unrelated types in one pool, and per-layout capacity.
//! - [`multi_pool_dyn_dispatch`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_dyn_dispatch.rs): A pipeline of differently sized trait objects backed by one pool.
//! - [`local_pool`](https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/local_pool.rs): `LocalPool`, `LocalMultiPool`, every local handle, and a `!Send` custom allocator.

extern crate alloc;

mod alloced;
mod atomic;
mod boxed;
mod builder;
mod chunk;
mod coerce;
mod common;
mod directory;
mod error;
mod geometry;
mod layout_pool;
mod local_alloc;
mod local_box;
mod local_multi_builder;
mod local_multi_pool;
mod local_pool;
mod local_rc;
mod multi_builder;
mod multi_pool;
mod pool;
#[cfg(any(test, feature = "stats"))]
mod pool_stats;
mod rc;
mod slot;
mod sync;
#[cfg(test)]
#[cfg(not(loom))]
#[cfg_attr(coverage_nightly, coverage(off))] // Test-only observation and abort interception.
mod test_hooks;

pub use alloced::Alloc;
pub use boxed::Box;
pub use builder::PoolBuilder;
pub use coerce::Coercion;
pub use error::AllocError;
pub use local_alloc::LocalAlloc;
pub use local_box::LocalBox;
pub use local_multi_builder::LocalMultiPoolBuilder;
pub use local_multi_pool::LocalMultiPool;
pub use local_pool::{LocalPool, LocalPoolBuilder};
pub use local_rc::LocalRc;
pub use multi_builder::MultiPoolBuilder;
pub use multi_pool::MultiPool;
pub use pool::Pool;
#[cfg(any(test, feature = "stats"))]
#[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
pub use pool_stats::PoolStats;
pub use rc::Rc;
pub use sync::Arc;
