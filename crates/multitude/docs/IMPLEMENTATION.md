# Multitude implementation guide

This guide explains the implementation choices behind the allocation model in
[`DESIGN.md`](DESIGN.md). The public rustdoc remains the source for caller
contracts.

## Shared chunk operations

`ChunkOps` defines the operations that vary between atomic and local chunks:
header recovery, payload access, reference changes, cache links, and teardown.
`ChunkProvider` drives the `Chunk` family and `LocalChunkProvider` drives the
`LocalChunk` family through the same `ChunkMutator` algorithms. The raw chunk
type remains part of every pointer path, so a handle cannot adopt a chunk from
the other family.

## Local chunk ownership

`LocalChunk` stores its chunk reference count in `Cell<usize>`. The local
allocator checks and changes that counter directly because all accesses stay on
one thread. The handle hot path therefore avoids atomic instructions and does
not need the atomic provider's `LARGE_SHARED_REF_SURPLUS`.

The atomic chunk precredits a large surplus to transfer one reference without
an atomic operation on each handout. The local chunk instead keeps a direct
checked counter and can perform one ordinary increment for each handle. Both
families preserve the same rule: each owner receives one chunk reference, and
the unique zero-reference transition returns the chunk to its cache or backing
allocator.

## In-place reset

`LocalArena::reset` takes exclusive access to the arena. When
`retired_local` is empty and the current chunk has reference count one, no
escaped owner or arena-lifetime borrow remains. The reset path can rewind that
chunk in place and avoid cache churn and a new backing allocation. Any escaped
owner makes the current chunk shared; reset detaches it so the owner continues
to protect its data. Retired chunks are released in the normal cache path.

## Smart-pointer family separation

`thin_dst.rs` contains separate layouts and refcount types for `LocalRc` and the
atomic `Rc`/`Arc` paths. A local `u32` count occupies the prefix without an
atomic alignment requirement. The value metadata and chunk-header recovery
remain common, but construction always selects a local or atomic chunk family.
This separation prevents a mismatched local handle and atomic chunk from being
combined through a raw-pointer conversion.

## Reentrant refill

Allocator callbacks are external code. `LocalArena::refill` therefore removes
and drops the displaced mutator before it invokes the provider, and no
`CurrentChunk` or provider `RefCell` borrow crosses that callback. A callback
may re-enter the same arena through an `&LocalArena`, install another chunk, and
allocate an arena-lifetime `Alloc`.

After acquisition, refill removes the reentrant current chunk. If it handed out
an `Alloc`, the arena moves that chunk to `retired_local` and keeps it alive for
the surrounding arena borrow. Refill can then install the outer chunk. This
ordering prevents an outer installation from overwriting a live reentrant
buffer and allows allocation and deallocation callbacks to re-enter safely.
