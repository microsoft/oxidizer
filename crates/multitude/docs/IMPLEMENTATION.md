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

`ChunkOps` selects the freezable prefix for its chunk family. Its intrusive
retired-list link also retains the chunk family in the pointer type.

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
escaped owner or arena-lifetime borrow holds the current chunk (owners of
earlier detached chunks may remain live). The reset path can rewind that
chunk in place and avoid cache churn and a new backing allocation. Any escaped
owner prevents rewinding its own backing chunk. If the arena has rolled over,
that chunk may differ from the current chunk. Reset detaches a non-rewindable
chunk so each escaped owner continues to protect its data. Retired chunks are
released in the normal cache path.

## Smart-pointer family separation

`thin_dst.rs` contains separate layouts and refcount types for `LocalRc` and the
atomic `Rc`/`Arc` paths. A local `u32` count occupies the prefix without an
atomic alignment requirement. The value metadata and chunk-header recovery
remain common, but construction always selects a local or atomic chunk family.
This separation prevents a mismatched local handle and atomic chunk from being
combined through a raw-pointer conversion.

Local smart-owner constructors adopt a family-tagged thin payload. This keeps
the local chunk family attached to the pointer until the constructor transfers
the payload and its chunk reference into the handle.

## Reentrant refill

Allocator callbacks are external code. `LocalArena::refill` detaches the
current chunk and retires or drops it before acquiring a replacement. No
`CurrentChunk` or provider `RefCell` borrow crosses the acquisition callback.
After acquisition, it constructs the new mutator and installs it. If the
callback re-entered the arena and installed another chunk, refill retires or
drops that reentrant chunk during installation. A callback may re-enter the
same arena through an `&LocalArena`, install another chunk, and allocate an
arena-lifetime `Alloc`.

If a detached or reentrant chunk handed out an `Alloc`, the corresponding
retirement records that chunk in `retired_local` and keeps it alive for the
surrounding arena borrow. This ordering releases the outer chunk before the
budget is checked, then prevents the outer refill from overwriting a live
reentrant buffer. It keeps allocation and deallocation callbacks reentrant.

## Derive implementations

The `DeserializeIn` and `LocalDeserializeIn` procedural macros use separate
implementation entry points in `multitude_macros_impl`. Both implement the
arena-carrying seed contract. `LocalDeserializeIn` supports internally tagged,
adjacently tagged, and untagged enums through its local replay support.
`DeserializeIn` currently rejects those representations.

## Parallel-family architecture

The shared and local families use the same algorithms but select different
chunk ownership and synchronization. The following table maps the maintainer
counterparts.

Helper types that do not retain a `LocalArena` handle or `LocalChunk` reference
can still inherit `Send` and `Sync`. For example, borrowed slice iterators from
`&LocalVec` and `&mut LocalVec` are `core::slice::Iter` and `IterMut`, and
`de::LocalDeserializeSeed<T>` is stateless. This is sound because these helpers
never access local chunk state.

| Area | Shared family | Local family | Shared or intentional difference |
| --- | --- | --- | --- |
| Chunk behavior | `ChunkOps<A>` with `Chunk<A>` | `ChunkOps<A>` with `LocalChunk<A>` | `ChunkMutator<A, C>`, `CurrentChunk<A, C>`, `ChunkRef<A, C>`, and `RetiredLocalChunks<A, C>` carry the selected chunk type |
| Arena | `arena/` | `local_arena/` | Shared provider algorithms; local counters and links never use crate-owned atomics |
| Unique owner | `box.rs` | `local_box.rs` | Equivalent public conversion and ownership surface |
| Shared owner | `rc.rs` and `arc.rs` | `local_rc.rs` | `Arc` is an intentional local-family exclusion |
| Borrowed or owned | `cow.rs` | `local_cow.rs` | Local ownership uses `LocalBox` |
| Vectors | `vec/` | `vec/local/` | `ArenaBuf` and `thin_dst` are shared internals; see the [shared and local freeze comparison](DESIGN.md#growable-collections-and-zero-copy-freeze) |
| Strings | `strings/` | `strings/local/` | The `vec!`, `format!`, and `format_utf16!` macros support both allocation families |
| Integrations | `bytemuck.rs`, `zerocopy.rs`, `allocator_impl.rs`, `de/` | `local_bytemuck.rs`, `local_zerocopy.rs`, local allocator branches, `de/local*` | Keep feature gates, allocation limits, and serde behavior aligned |
| Derives | `DeserializeIn` | `LocalDeserializeIn` | Both enter through `multitude_macros_impl`; enum representation support intentionally differs as documented above |

`Arc`, `bytes`, `bytesbuf`, and `de::Value` are intentional shared-family-only
features. No local counterpart is required for them. `ArenaBuf`, `thin_dst`,
chunk traits, and the macro front ends remain shared only when their selected
arena and chunk type preserve local-family thread confinement.

## Parallel-family maintenance checklist

When adding an API, fixing a bug, or changing an invariant:

1. Find the row for the affected area in the parity table and inspect both
   implementations, including conversion traits and feature-gated modules.
2. Decide whether the change applies to both families or belongs to a
   documented exclusion. Record a deliberate exclusion in the table or the
   public design documentation.
3. Apply behavior and documentation changes to the counterpart. Keep shared
   algorithms generic over `ChunkOps` and select explicit local or shared
   chunk types at the boundary.
4. Preserve zero crate-owned atomics in every `Local*` type. Add or update
   static `Send` and `Sync` assertions for new thread-mobility claims.
5. Keep `cfg` branches and feature combinations aligned. Wrap doctests that
   need `serde_json`, `serde`, `macros`, `utf16`, or another feature with the
   hidden shim described in `docs/feature-gated-doctests.md`.
6. Test public behavior in both families. Check constructors, conversion
   direction, comparison traits, reset behavior, escaped handles, and custom
   allocator paths.
7. Regenerate generated documentation with the Anvil recipes after
   implementation and examples compile. Do not edit generated crate README
   files by hand.
8. Run default-feature and all-feature tests plus Clippy for all affected
   targets.
