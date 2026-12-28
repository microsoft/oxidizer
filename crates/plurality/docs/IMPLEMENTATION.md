# Plurality — Implementation

This document set describes how the architecture in [`DESIGN.md`](./DESIGN.md)
is realised internally. It covers the parts that are not user-visible: how the
pool forms share one body of machinery, how slot geometry is computed and kept
consistent, how handles find their way home without a back-pointer, how the
layout router works, and how the whole thing is measured and verified. For the
public contract see the crate-level rustdoc; for ideas that are not part of the
crate, see [`TODO.md`](./TODO.md).

This page is the orientation layer: the module map, the layering, and the
overall shape of the machinery. Each area document takes one part of that
picture and goes deeper.

## Pool families and layering

The public pools combine two independent axes. The geometry axis asks whether
the slot shape is known at compile time. The core axis asks whether the pool
uses atomics for detachable cross-thread reclamation or `Cell` state for static
thread confinement.

```text
                        geometry axis
                typed                         routed
            ┌─────────────────────────┬──────────────────────────┐
 atomic     │ Pool<T, A>              │ MultiPool<A>              │
 core       │ PoolInner<A,            │ router + LayoutPool<A,   │
            │ TypedGeometry<T,       │ AtomicCore>               │
            │ AtomicU32>,            │                            │
            │ AtomicCore>             │                            │
            ├─────────────────────────┼──────────────────────────┤
 local      │ LocalPool<T, A>         │ LocalMultiPool<A>         │
 core       │ PoolInner<A,            │ router + LayoutPool<A,    │
            │ TypedGeometry<T,        │ LocalCore>                │
            │ Cell<u32>>, LocalCore>  │                            │
            └─────────────────────────┴──────────────────────────┘
                                      │
                                      ▼
              PoolInner<A, G, C> -> PoolCore<C>
              PoolCore { ops: C, teardown: fn(...) }
```

`PoolCore<C>` has an operations object and a type-erased teardown callback. The
operations object owns the free-list head, pool reference count, chunk count,
and statistics counter. The geometry provider supplies layout answers. The
core provider supplies all atomic or local operations. `PoolInner` owns the
chunk directory, allocator, geometry, sizing, and self address.

## Pool cores

`PoolCoreOps` selects the bookkeeping operations used by `PoolInner` and
`LayoutPool`. `AtomicCore` owns the atomic state used by the atomic-backed
forms. Its atomics support cross-thread reclamation by eligible detached
handles, while allocation remains single-threaded. `LocalCore` uses only
`Cell<u32>` and `Cell<usize>` for the same state.
All core operations use inlined implementations. Neither core exposes a
separate feature selection: the public wrapper chooses one concrete core, and
monomorphization removes the other from that use.

`SlotGeometry<S>` is parameterized by the concrete slot-counter type. This
keeps the slot layout exact for both `AtomicU32` and `Cell<u32>`. The split
matters under Loom because Loom's instrumented atomic may not have the layout
of a plain atomic. `TypedGeometry<T, S>::CHECK` verifies the compiler layout
for each counter type, including zero-sized and over-aligned values.

`PoolCoreOps::pop_free` returns the resolved slot pointer. The local fast path
performs one directory lookup. Local free-list and count updates are direct
cell reads and writes, so they contain no memory fence or loop.

The shared chunk-growth path publishes only after allocation and directory
reservation complete. It then re-reads the chunk count before deriving the new
chunk identity. This keeps reentrant allocator growth from being overwritten
by the outer operation. Multi-pool installation repeats duplicate, capacity,
and layout-cap checks after allocator cloning.

Handle teardown uses an RAII slot guard. The value destructor runs before the
guard returns the slot to the free list. The guard still reclaims the slot
when the destructor unwinds. `LocalAlloc` uses the same guard without changing
the pool count because its pool borrow already keeps the core alive.

## Area documents

- [Slot geometry](./implementation/geometry.md) — the formulas that place a
  value, its reference count and its index inside a slot, the geometry provider
  that supplies them at compile time or at run time, and the checks that keep
  the two derivations honest.
- [The pool body](./implementation/pool-body.md) — the core data structures,
  the slot lifecycle and the intrusive free list, the chunk directory and its
  index arithmetic, growth, pointer recovery, the two reference counts,
  teardown, construction, failure and statistics.
- [Handles](./implementation/handles.md) — the atomic and local handle families:
  their representation, drop paths, auto-trait and variance behaviour, the
  shared macro-generated surface, coercion and pinning.
- [The multi pool](./implementation/multi-pool.md) — the crate-private layout
  pool and the router in front of it: its state, lookup, interior mutability,
  installation, and ownership of the layout pools.
- [Allocator reentrancy](./implementation/reentrancy.md) — how allocator calls,
  multi-pool allocator cloning, and user-code callbacks can re-enter pools, and
  how cold paths keep state consistent.
- [Performance](./implementation/performance.md) — the cost model, what must
  not regress, and the benchmark decomposition that attributes each cost.
- [Verification](./implementation/verification.md) — the layered test strategy
  and the tools that implement it.

## Module map

Every module is private; the public surface is a set of re-exports from the
crate root plus the exported `coerce!` macro. The crate is `no_std` and depends
on `alloc`. The allocator abstraction comes from a single runtime dependency
and appears in the public API, so its two types are declared as permitted
external types.

| Module | Contents |
|---|---|
| `pool` | `Pool`, `PoolCore`, `PoolInner`, core operations, slot lifecycle, growth, pointer recovery and teardown. |
| `local_pool` | `LocalPool`, `LocalPoolBuilder`, and the local typed-pool surface. |
| `boxed`, `local_box` | `Box` and `LocalBox`. |
| `rc`, `local_rc` | `Rc` and `LocalRc`. |
| `alloced`, `local_alloc` | `Alloc` and `LocalAlloc`. |
| `multi_pool`, `local_multi_pool` | `MultiPool` and `LocalMultiPool`, built on the shared router. |
| `multi_builder`, `local_multi_builder` | Builders for the routed pools. |
| `layout_pool` | `LayoutPool`, the crate-private pool keyed on a runtime layout and concrete core. |
| `geometry` | `SlotGeometry<S>`, compile-time and run-time providers, and the two directions of slot addressing. |
| `chunk` | `ChunkHeader` and chunk-layout helpers. |
| `directory` | `reserve_one` and `Displaced`, the reservation primitive the chunk and layout directories grow through without a borrow live across an allocator call. |
| `slot` | `SlotCell`, the free-list sentinel, the pool-size ceiling and the reference-count overflow guard. |
| `sync` | `Arc`. |
| `common` | Macros emitting the forwarding impls shared by all handles. |
| `coerce` | The `Coercion` token, `unsize()` and the `coerce!` macro. |
| `builder` | `PoolBuilder` and the typed pool's configuration validation. |
| `error` | `AllocError` and its private `ErrorKind`. |
| `pool_stats` | `PoolStats`, compiled under tests or the `stats` feature. |
| `atomic` | A re-export shim that swaps in `loom`'s atomics under `--cfg loom`. |
| `test_hooks` | Unit-test hooks for slot limits and abort observation. |
| `lib` | Crate documentation, module wiring, and public re-exports. |

## Parallel-family parity matrix & maintenance checklist

Shared machinery is the source of truth. Wrappers should remain thin and
parallel so an invariant cannot be fixed in one family while left broken in the
other.

| Shared machinery | Typed atomic / routed atomic | Typed local / routed local |
|---|---|---|
| `PoolCoreOps`, `PoolCore`, `PoolInner` | `AtomicCore` | `LocalCore` |
| `SlotGeometry<S>`, `TypedGeometry`, `RuntimeGeometry` | `AtomicU32` slot metadata | `Cell<u32>` slot metadata |
| Layout pool | `LayoutPool<A, AtomicCore>` | `LayoutPool<A, LocalCore>` |
| Router and directory publication | `MultiPool` | `LocalMultiPool` |

| Atomic wrapper | Local counterpart | Parallel responsibility |
|---|---|---|
| `pool.rs` | `local_pool.rs` | typed pool construction, allocation surfaces, queries, stats, and drop |
| `boxed.rs` | `local_box.rs` | unique detached handles |
| `rc.rs` | `local_rc.rs` | shared non-atomic slot handles |
| `alloced.rs` | `local_alloc.rs` | scoped unique handles |
| `multi_pool.rs` | `local_multi_pool.rs` | routing allocation surfaces, queries, and drop |
| `multi_builder.rs` | `local_multi_builder.rs` | sizing, caps, allocator choice, and validation |

`Arc` and cross-thread reclamation are intentionally absent from the local
family. `Rc` is still present on both sides: the local version uses local slot
metadata, while the atomic version uses an atomic slot word whose non-atomic
borrow remains confined to the occupied `Rc` window.

When adding or changing an API or invariant:

1. Start from the shared implementation and decide whether the change is
   geometric, core-specific, or wrapper-specific.
2. Update both wrapper modules in every applicable parity row. Preserve only
   intentional differences such as allocator bounds, auto traits, atomics,
   cross-thread reclamation, or `Arc`-only APIs.
3. Apply the same constructors, methods, docs, panic and error behavior,
   builder options, stats accounting, and pinning limits to both families.
4. Update public examples and doctests. Use an `!Send` payload and allocator
   for the local family where those properties are contractual.
5. Extend `tests/plurality_local.rs` and the atomic contract tests, including auto-trait
   and allocator-bound assertions.
6. Compare warm reuse, first growth, multi-chunk spill, routed hit/miss, and
   `?Sized` benchmark coverage. Register both Criterion and metabench rows
   when the operation belongs to both harnesses.
7. Update all affected implementation documents, the crate-level design
   summary, and the parity comments at the top of the source modules.

## The shape of the implementation

**Storage is chunked and immortal.** A pool owns a directory of chunks. A chunk
is one allocation holding a header followed by an array of slots. A slot holds
one value, counter/free-list storage selected by the core (`AtomicU32` for the
atomic-backed family or `Cell<u32>` for the local family), and a separate
`u32` in-chunk index. The selected storage type is an input to slot geometry;
construction and reclamation must use the same selection. Chunks never move
and are never freed individually; the pool releases them all at teardown.
That is what makes addresses stable and makes back-references from a chunk to
its pool safe to follow.

**Free slots are an intrusive, index-based list.** The head lives in the
selected `PoolCoreOps`, as either an atomic `u32` or a `Cell<u32>`, and each
free slot stores the next index in the same word it uses as a reference count
while occupied. The atomic family has a lock-free multi-producer push and a
single allocation-thread pop. The local family performs the same list
transitions without atomics because all accesses stay on one thread.

**Reclamation is arithmetic, not a lookup.** A handle stores a pointer to the
value and nothing else. To free, it derives the slot geometry from the value's
own size and alignment, steps to the reference count and the index, steps back
to the chunk header, and reads the pool pointer stored there. No handle ever
needs to know which pool object produced it, which is what keeps handles one
pointer wide and what lets the multi pool put its router on the allocation path
alone.

**Two reference counts express two lifetimes.** For shared handles, the
per-slot count owns the value. The pool-level count in `PoolCore` owns the
memory: one unit for the pool object and one for each live detachable
allocation. When the pool object or an allocation's final detachable handle
releases the last unit, it runs the teardown hook stored in `PoolCore`, so
teardown works without ever naming the element type and without reaching the
pool object.

**One thread allocates at a time.** `Pool` is `Send` and not `Sync`, so a
shared reference to it cannot be shared across threads; the chunk directory and
the free-list pop are therefore single-threaded, while atomic detached frees
run concurrently. `LocalPool` and its handles are `!Send + !Sync`, so every
local operation remains on one thread and can use non-atomic bookkeeping.

**Handles are thin and their shared surface is generated.** The atomic family
covers detached unique ownership, atomic and non-atomic shared ownership, and
bound unique ownership. The local family mirrors the unique, shared, and
bound forms with `Cell` bookkeeping and static thread confinement. Common
forwarding impls come from macros for sized and `?Sized` payloads.

**Instrumentation is compiled out when unused.** Structural queries are always
available; the cumulative counters exist only under the `stats` feature, and
the `loom` configuration swaps the atomics for instrumented ones.
