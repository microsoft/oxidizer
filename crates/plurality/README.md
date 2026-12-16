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
Borrowed [`Alloc`][__link14] handles still occupy slots. A positive [`Pool::available`][__link15]
result therefore does not guarantee that an allocation will succeed without
concurrent activity; an allocation attempt is the authoritative check.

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

Plurality’s pinned operations require `A: 'static`: pinning a [`Box`][__link28]
through operations such as [`Box::into_pin`][__link29] or [`Box::as_pin_mut`][__link30],
allocating pinned [`Arc`][__link31] or [`Rc`][__link32] owners from an existing [`Pool`][__link33] or
[`MultiPool`][__link34] through operations such as [`Pool::alloc_arc_pin`][__link35] and
[`Pool::alloc_rc_pin`][__link36], and unsizing a pinned shared owner through
[`Arc::unsize_pin`][__link37] or [`Rc::unsize_pin`][__link38]. Building a pool with
[`PoolBuilder::build`][__link39] or [`MultiPoolBuilder::build`][__link40] and performing ordinary
allocations do not require it. [`core::pin::Pin::new`][__link41] also does not require
it for an existing owner whose target is [`Unpin`][__link42].

Each detachable allocation holds one pool-level reference. Cloning an
[`Arc`][__link43] or [`Rc`][__link44] adds only a per-slot reference, not another pool-level
reference. Forgetting a detachable owner leaks its slot and leaves that
pool-level reference outstanding. That reference prevents Plurality from
tearing down that pool, or its layout pool in a [`MultiPool`][__link45], and retains
the stored allocator instance without arranging later cleanup. Other layout
pools can still release their chunks.

The pool-level reference alone does not prevent an external owner, such as
the owner of a borrowed arena, from reclaiming externally owned backing
storage after an allocator’s borrow ends. However, `A: 'static`, as required
by Plurality’s pinned operations, excludes shorter-lived allocator borrows.
In that case, the [`Allocator`][__link46] contract
keeps the allocated chunks valid even if `T::drop` never runs. `A: 'static`
does not require the pool or allocator value to be global.

## Cargo features

* **`std`** *(enabled by default)* — integrates with the standard library
  through [`allocator-api2`][__link47]’s `std` feature. The crate is otherwise
  `no_std` (it needs only [`alloc`][__link48]); disable default features to build for
  a `no_std` target.
* **`stats`** *(disabled by default)* — enables runtime allocation
  statistics through the `PoolStats` type and the `stats()` method on every
  pool variant. The accounting counters are compiled in only when this
  feature is active, so leaving it off keeps the pool free of tracking
  overhead and its counter costs.

## Type erasure

[`Box<T>`][__link49], [`Arc<T>`][__link50], and [`Rc<T>`][__link51] are generic over `T: ?Sized`, so they can
hold an unsized value — a trait object or a slice — while the value stays in
its pool slot. A sized handle is converted with [`Box::unsize`][__link52] /
[`Arc::unsize`][__link53] / [`Rc::unsize`][__link54], which take a compiler-checked
[`Coercion`][__link55]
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
extra pointer metadata (vtable or length) just like [`alloc::boxed::Box`][__link56], and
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

Runnable programs covering larger scenarios:

* [`pool_basic`][__link57]: The handle flavors, address stability, and slot reuse.
* [`pool_across_threads`][__link58]: Sharing a pool through a `Mutex` and reclaiming slots from worker threads.
* [`multi_pool_basic`][__link59]: Values of unrelated types in one pool, and per-layout capacity.
* [`multi_pool_dyn_dispatch`][__link60]: A pipeline of differently sized trait objects backed by one pool.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/plurality">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbH4VZYxu0HQUbUrOHjOMU82Abmfd467pt8R8bPp5GrLb_HpxhZIKDbmFsbG9jYXRvci1hcGkyZTAuNC4wbmFsbG9jYXRvcl9hcGkygmlwbHVyYWxpdHllMC4yLjY
 [__link0]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link1]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link10]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link11]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link12]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link13]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link14]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link15]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool::available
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
 [__link28]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link29]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::into_pin
 [__link3]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link30]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::as_pin_mut
 [__link31]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link32]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link33]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
 [__link34]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link35]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool::alloc_arc_pin
 [__link36]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool::alloc_rc_pin
 [__link37]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc::unsize_pin
 [__link38]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc::unsize_pin
 [__link39]: https://docs.rs/plurality/0.2.6/plurality/?search=PoolBuilder::build
 [__link4]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link40]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPoolBuilder::build
 [__link41]: https://doc.rust-lang.org/stable/core/?search=pin::Pin::new
 [__link42]: https://doc.rust-lang.org/stable/std/marker/trait.Unpin.html
 [__link43]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link44]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link45]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link46]: https://docs.rs/allocator-api2/0.4.0/allocator_api2/?search=alloc::Allocator
 [__link47]: https://crates.io/crates/allocator-api2
 [__link48]: https://doc.rust-lang.org/stable/alloc
 [__link49]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link5]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link50]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc
 [__link51]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc
 [__link52]: https://docs.rs/plurality/0.2.6/plurality/?search=Box::unsize
 [__link53]: https://docs.rs/plurality/0.2.6/plurality/?search=Arc::unsize
 [__link54]: https://docs.rs/plurality/0.2.6/plurality/?search=Rc::unsize
 [__link55]: https://docs.rs/plurality/latest/plurality/struct.Coercion.html
 [__link56]: https://doc.rust-lang.org/stable/alloc/?search=boxed::Box
 [__link57]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_basic.rs
 [__link58]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/pool_across_threads.rs
 [__link59]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_basic.rs
 [__link6]: https://docs.rs/plurality/0.2.6/plurality/?search=Alloc
 [__link60]: https://github.com/microsoft/oxidizer/blob/main/crates/plurality/examples/multi_pool_dyn_dispatch.rs
 [__link7]: https://docs.rs/plurality/0.2.6/plurality/?search=Box
 [__link8]: https://docs.rs/plurality/0.2.6/plurality/?search=MultiPool
 [__link9]: https://docs.rs/plurality/0.2.6/plurality/?search=Pool
