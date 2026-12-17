<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/plurality/logo.png" alt="Plurality Logo" width="96">

# Plurality

[![crate.io](https://img.shields.io/crates/v/plurality.svg)](https://crates.io/crates/plurality)
[![docs.rs](https://docs.rs/plurality/badge.svg)](https://docs.rs/plurality)
[![MSRV](https://img.shields.io/crates/msrv/plurality)](https://crates.io/crates/plurality)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

A growable, fixed-slot object pool that hands out thin smart pointers.

A [`Pool<T>`][__link0] allocates `T` values from reusable slots and returns
single-pointer-wide smart pointers that deref to `&T`. It grows on demand and
never moves a value once allocated, so the pointers stay valid until they are
dropped. The handle types cover owned vs. shared and bound vs. `'static`:

* [`Box<T>`][__link1] — unique owner, `Send` when `T: Send` and `A: Send + Sync`, may
  outlive the pool.
* [`Alloc<'pool, T>`][__link2] — unique owner that borrows the pool; allocation and
  reclamation skip pool-reference updates, but it is `!Send` and cannot
  outlive the pool.
* [`Arc<T>`][__link3] — shared, atomically reference-counted, `Send + Sync` when
  `T: Send + Sync` and `A: Send + Sync`.
* [`Rc<T>`][__link4] — shared, non-atomically reference-counted, `!Send` (cheaper
  clone/drop than [`Arc`][__link5] for single-threaded sharing).

Every handle derefs to `&T`. [`Alloc`][__link6] always gives `&mut T` because it is a
unique pool-borrowed owner. [`Box`][__link7] gives `&mut T` when `T: Unpin`. Dropping
the last handle to an allocation runs `T`’s destructor and returns the slot
to the pool.

A [`MultiPool`][__link8] moves the element type from the pool to each allocation, so
one pool object backs values of many types. It creates an internal layout
pool for each distinct slot shape it sees and routes each value to the pool
serving that shape, so a value occupies exactly the space a pool dedicated
to its type would give it, while handing out the same handles with the same
guarantees.

Use [`Pool<T>`][__link9] for a working set that repeatedly allocates one value type,
and [`MultiPool`][__link10] for heterogeneous recycled values. Both flavors suit
stable-address data structures and workloads that need a capacity limit.
Slots are reused without a chunk-allocation call. `max_chunks` bounds a
[`Pool<T>`][__link11] or one [`MultiPool`][__link12] layout pool; bounding aggregate
[`MultiPool`][__link13] growth also requires `max_layouts`, and total memory depends
on the layouts and effective chunk sizes. Prefer a general allocator for
long-lived values or an arena when values can all be reclaimed together.
Borrowed [`Alloc`][__link14] and [`LocalAlloc`][__link15] handles still occupy slots. A
positive availability result does not guarantee that another allocation
will succeed; the allocation operation is the authoritative check.

## Pool variants

|Capability|`Pool` / `MultiPool`|`LocalPool` / `LocalMultiPool`|
|----------|--------------------|------------------------------|
|Thread affinity|Pool may move if its allocator is `Send`; value transfer depends on the handle|Pool and handles stay on one thread|
|Can outlive the pool|`Box`, `Rc`, `Arc`|`LocalBox`, `LocalRc`|
|Borrows the pool|`Alloc`|`LocalAlloc`|
|Pool bookkeeping|Supports cross-thread reclamation of eligible detached handles|No crate-owned atomic bookkeeping; reclamation stays local|
|Construction bounds|`Pool`: `Allocator`; `MultiPool`: `Allocator + Clone`|`LocalPool`: `Allocator`; `LocalMultiPool`: `Allocator + Clone`|

Detached handles may outlive their pool; a borrowed handle cannot. Local
`len` counts live detached allocations (a cloned `LocalRc` does not increase
the count, and `LocalAlloc` is excluded), `is_empty` tests whether `len` is
zero, and `available` reports allocated capacity minus `len`. A live
`LocalAlloc` still occupies a slot, so a positive `available` result does
not guarantee that another allocation can fit. Attempt the allocation and
handle any error when capacity matters.

## Performance

See [`PERF.md`][__link16]
for measured wall-clock numbers: the cost of each handle type, the cost of
serving many types from one pool, a churn workload against the system
allocator, and head-to-head comparisons with the other Rust pooling crates.

## Concurrency model

[`Pool<T>`][__link17] is `Send + !Sync`: allocating takes `&Pool`, so exactly one
thread allocates at a time (the whole pool can still be *moved* between
threads). The `Send` handles ([`Box`][__link18]/[`Arc`][__link19]) may be dropped from any thread;
the `!Send` handles ([`Alloc`][__link20]/[`Rc`][__link21]) stay on their thread.

Moving a pool is independent of moving its values: [`Pool<T>`][__link22] is `Send`
when the allocator is, whatever `T` is, because a pool owns no values and
offers no way to reach one. Thread mobility for values is carried entirely
by the handles. [`MultiPool`][__link23] follows the same rule, which is what lets one
pool hold values of types with different thread affinities at once.

Serving several threads from one pool is ordinary: wrap it in a `Mutex` and
keep only allocation inside the critical section. Dropping a detachable
handle ([`Box`][__link24]/[`Arc`][__link25]/[`Rc`][__link26]) needs no lock, so reclamation runs unlocked
and in parallel. [`Alloc`][__link27] is the exception: it borrows the pool, so the
guard must outlive it.

## Memory allocation

The pool allocates chunks from the supplied allocator and retains them until
teardown.

## Pinning

Ordinary allocations do not require `A: 'static`, nor does
[`core::pin::Pin::new`][__link28] when it wraps an existing owner whose target is
[`Unpin`][__link29].

Plurality’s pinned operations require `A: 'static`: [`Box::into_pin`][__link30],
`From<Box<T, A>> for Pin<Box<T, A>>`, [`Box::as_pin_mut`][__link31],
[`Box::assume_init_pin`][__link32], [`LocalBox::into_pin`][__link33],
`From<LocalBox<T, A>> for Pin<LocalBox<T, A>>`, [`LocalBox::as_pin_mut`][__link34],
[`LocalBox::assume_init_pin`][__link35], [`Arc::unsize_pin`][__link36], [`Rc::unsize_pin`][__link37],
[`LocalRc::unsize_pin`][__link38], and the pinned allocation methods on [`Pool`][__link39],
[`LocalPool`][__link40], [`MultiPool`][__link41], and [`LocalMultiPool`][__link42]. A detachable owner
carries a pool claim. Forgetting that owner permanently leaks its slot and
pool claim, retaining `PoolInner`, its stored allocator instance (or a
layout pool’s cloned allocator in a multi pool), and the chunks even after
the pool and every other handle are dropped. This keeps the storage valid
if `T::drop` has not run, as guaranteed by the
[`Allocator`][__link43] contract. The `'static` bound
excludes allocator types with shorter-lived borrows, which could otherwise
reclaim storage while the claim remains. It does not require the pool or
allocator value to be global.

## Cargo features

* **`std`** *(enabled by default)* — integrates with the standard library
  through [`allocator-api2`][__link44]’s `std` feature. The crate is otherwise
  `no_std` (it needs only [`alloc`][__link45]); disable default features to build for
  a `no_std` target.
* **`stats`** *(disabled by default)* — enables the `PoolStats` type and the
  `stats()` method on every pool variant. The accounting counters are
  compiled in only when this feature is active, so leaving it off avoids
  tracking overhead and its counter costs.

## Type erasure

[`Box<T>`][__link46], [`LocalBox<T>`][__link47], [`Arc<T>`][__link48], [`Rc<T>`][__link49], and [`LocalRc<T>`][__link50] are
generic over `T: ?Sized`, so they can hold an unsized value — a trait object
or a slice — while the value stays in its pool slot. A sized handle is
converted with [`Box::unsize`][__link51] / [`LocalBox::unsize`][__link52] / [`Arc::unsize`][__link53] /
[`Rc::unsize`][__link54] / [`LocalRc::unsize`][__link55], which take a compiler-checked
[`Coercion`][__link56]
token:

```rust
trait Value {
    fn value(&self) -> u32;
}

impl Value for u32 {
    fn value(&self) -> u32 {
        *self
    }
}

use plurality::{Box, Pool, coerce};

let pool = Pool::<u32>::new();
let b = pool.alloc_box(7u32);
let erased = Box::unsize(b, coerce!(dyn Value));
assert_eq!(erased.value(), 7);
```

A sized handle stays exactly one pointer wide; the unsized forms carry the
extra pointer metadata (vtable or length) just like [`alloc::boxed::Box`][__link57], and
reclaim the slot from the value’s runtime size and alignment on drop.

## Examples

```rust
use plurality::Pool;

let pool = Pool::<u32>::builder().chunk_size(64).build();

// Unique, mutable ownership.
let mut a = pool.alloc_box(1);
*a += 10;
assert_eq!(*a, 11);

// Shared ownership.
let b = pool.alloc_arc(2);
let b2 = b.clone();
assert_eq!(*b2, 2);
```

Bounding capacity and handling exhaustion without panicking:

```rust
use plurality::Pool;

let pool = Pool::<u32>::builder().chunk_size(1).max_chunks(1).build();
let _held = pool.alloc_box(1);
// The single slot is taken, so this reports failure instead of panicking.
assert!(pool.try_alloc_box(2).is_err());
```

A thread-confined pool accepts `!Send` state and detached handles can keep
that state after the pool drops:

```rust
use alloc::rc::Rc;
use core::cell::RefCell;

use plurality::LocalPool;

let pool = LocalPool::new();
let value = pool.alloc_rc(Rc::new(RefCell::new(1)));
let surviving_clone = value.clone();
drop(pool);
*surviving_clone.borrow_mut() = 2;
assert_eq!(*value.borrow(), 2);
```

Runnable programs covering larger scenarios:

* [`pool_basic`][__link58]: The handle flavors, address stability, and slot reuse.
* [`pool_across_threads`][__link59]: Sharing a pool through a `Mutex` and reclaiming slots from worker threads.
* [`multi_pool_basic`][__link60]: Values of unrelated types in one pool, and per-layout capacity.
* [`multi_pool_dyn_dispatch`][__link61]: A pipeline of differently sized trait objects backed by one pool.
* [`local_pool`][__link62]: `LocalPool`, `LocalMultiPool`, every local handle, and a `!Send` custom allocator.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/plurality">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbATF0FzG04T8b9lWzqWkMrE0bfCnmsvNCPMsb1r_1fZDNgT5hZIKDbmFsbG9jYXRvci1hcGkyZTAuNC4wbmFsbG9jYXRvcl9hcGkygmlwbHVyYWxpdHllMC4yLjY
 [__link0]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link1]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link10]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link11]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link12]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link13]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link14]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link15]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalAlloc
 [__link16]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/docs/PERF.md
 [__link17]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link18]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link19]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link2]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link20]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link21]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link22]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link23]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link24]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link25]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link26]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link27]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link28]: https://doc.rust-lang.org/stable/core/?search=pin::Pin::new
 [__link29]: https://doc.rust-lang.org/stable/std/marker/trait.Unpin.html
 [__link3]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link30]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::into_pin
 [__link31]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::as_pin_mut
 [__link32]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::assume_init_pin
 [__link33]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalBox::into_pin
 [__link34]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalBox::as_pin_mut
 [__link35]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalBox::assume_init_pin
 [__link36]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc::unsize_pin
 [__link37]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc::unsize_pin
 [__link38]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalRc::unsize_pin
 [__link39]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link4]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link40]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalPool
 [__link41]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link42]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalMultiPool
 [__link43]: https://docs.rs/allocator-api2/0.4.0/allocator_api2/?search=alloc::Allocator
 [__link44]: https://crates.io/crates/allocator-api2
 [__link45]: https://doc.rust-lang.org/stable/alloc
 [__link46]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link47]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalBox
 [__link48]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link49]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link5]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link50]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalRc
 [__link51]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::unsize
 [__link52]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalBox::unsize
 [__link53]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc::unsize
 [__link54]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc::unsize
 [__link55]: https://docs.rs/plurality/0.2.6/plurality/?search=LocalRc::unsize
 [__link56]: https://docs.rs/plurality/latest/plurality/struct.Coercion.html
 [__link57]: https://doc.rust-lang.org/stable/alloc/?search=boxed::Box
 [__link58]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_basic.rs
 [__link59]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_across_threads.rs
 [__link6]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link60]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_basic.rs
 [__link61]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_dyn_dispatch.rs
 [__link62]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/local_pool.rs
 [__link7]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link8]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link9]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
