# TODO

This file tracks open work for the `coseva` workspace.
Delete completed items instead of marking them done so the list stays focused on remaining work.
Paths under `src/`, `tests/`, `benches/`, `scripts/`, and `docs/` are relative to `crates/coseva/`.
Paths that start with `crates/` are relative to the repository root.

Open feature items:

- [F7](#f7): Support string interning for decoded, deserialized, and encoded fields.
- [F9](#f9): Support decoding into a caller-supplied allocator or arena.

## Features

<a id="f7"></a>
### F7: Support string interning for decoded, deserialized, and encoded fields

Area: `src/encoding/`, `src/serde/` | Priority: Low | Effort: Large

Real CSV columns often repeat values such as state codes, currencies, statuses, and categories.
Today, each occurrence allocates a separate `String`.
String interning (storing one shared copy of each unique string) allocates each distinct value once and returns a small handle for later copies.
For a low-cardinality column in a large file, that reduces millions of allocations to a few dozen.

This change is larger than `compact_str` support because an interner holds mutable state and the current traits do not carry state.
`DecodeField::decode_field` (`src/encoding/decode_field.rs:19`) accepts only the field bytes, index, and name.
The first design decision is where the interner state lives and how it reaches a field decoder.
Three designs are possible: a thread-local store, a parameter passed through `DecodeRecord`, or a separate decode entry point that takes `&mut Interner`.
The rest of the design depends on that choice.

On the encoding side, interning deduplicates output only if the emitter tracks what it wrote earlier.
That uses a different mechanism and does not have to ship with the reading side.

Interning adds overhead, so benchmarks can show that it does not pay off.
Hashing field bytes likely costs more than the ~112 instructions that `benches/decode.rs` measures for a short `String`.
The benefit is lower allocation count and lower memory use, and only above a repetition threshold.
Use `benches/filter.rs` as a model to sweep column cardinality and find the threshold that decides whether this feature ships.

`TextRecord` is affected only through owned iteration.
Its storage is one contiguous buffer, so it has nothing to intern internally.
`IntoIterator for TextRecord` (`src/text_record.rs:668`) allocates a `String` per field, which is the exact case that interning targets.

Done when:

- Interning is available behind an off-by-default optional feature for decoding, deserialization, and encoding.
- A benchmark sweeps column cardinality and states the repetition rate where interning wins on allocation count and instructions.
- Documentation states that threshold so callers can tell whether their data benefits.

See also: the `compact_str` feature uses the same extension points and costs less for short fields.
Interning helps only when fields are too long to fit inline and repeat often.

---

<a id="f9"></a>
### F9: Support decoding into a caller-supplied allocator or arena

Area: open | Priority: Low | Effort: Large

Owned decoding always allocates through the global allocator.
Callers cannot place all records from one document into one arena (a memory block freed all at once).
The goal is to decode fields directly into an arena instead of allocating each `String` separately and copying it later.

The API surface is harder to design than the underlying mechanism.
`DecodeField::decode_field(bytes, index, name)` is an associated function with no context parameter, so an arena handle cannot reach a field decoder today.
`String` and `Vec<u8>` are bound to the global allocator, so arena support requires arena-backed field types wired through the same extension points that `compact_str` uses.
`allocator_api` is unstable, so `A: Allocator` requires nightly Rust.
`allocator-api2` and `bumpalo` work on stable Rust, at the cost of a dependency.

Compare three API designs before choosing one:

- Pass a decode-time context through a parallel trait so the arena reaches field decoders without changing the existing signature.
- Add an allocator parameter to the parser for its internal scratch and span buffers only, which is self-contained but does not cover user field types.
- Add an arena-scoped entry point that yields records whose fields borrow from the arena.

First measure how much benefit remains, because borrowed records already allocate nothing.
Arena allocation helps only when records must outlive the parser window.
This work must not change the default global-allocator path.

Done when:

- One API design is chosen and justified against the alternatives above.
- Callers can decode records into a caller-supplied arena and release them in one drop.
- Callgrind instruction counts for the existing owned and borrowed paths stay unchanged.
- A benchmark states what the arena saves over per-field global allocation so callers can judge the trade-off.

See also: F7 addresses allocation pressure through deduplication rather than lifetime.
Both features reuse the extension points that `compact_str` uses.
