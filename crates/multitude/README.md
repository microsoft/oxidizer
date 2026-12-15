<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Multitude Logo" width="96">

# Multitude

[![crate.io](https://img.shields.io/crates/v/multitude.svg)](https://crates.io/crates/multitude)
[![docs.rs](https://docs.rs/multitude/badge.svg)](https://docs.rs/multitude)
[![MSRV](https://img.shields.io/crates/msrv/multitude)](https://crates.io/crates/multitude)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Fast and flexible arena-based bump allocator.

`multitude` allocates phase-oriented values from chunks and reclaims their
storage in bulk. Escape-capable handles can retain and reclaim individual
chunks independently.

## Arena families

[`Arena`][__link0] is the multithreaded family. It can hold atomic [`Arc`][__link1] owners and
can move between threads when its backing allocator supports that move.
[`LocalArena`][__link2] is the single-threaded family for thread-affine workloads.
The named `Local*` arena, builder, collection, and handle types are neither
`Send` nor `Sync`, even when their contained values implement those traits.

|Capability|`Arena` family|`LocalArena` family|
|----------|--------------|-------------------|
|Arena|[`Arena`][__link3]|[`LocalArena`][__link4]|
|Unique escaping owner|[`Box<T>`][__link5]|[`LocalBox<T>`][__link6]|
|Non-atomic shared owner|[`Rc<T>`][__link7]|[`LocalRc<T>`][__link8]|
|Atomic shared owner|[`Arc<T>`][__link9]|not provided|
|Growable UTF-8 text|[`strings::String`][__link10]|[`strings::LocalString`][__link11]|
|Growable vector|[`vec::Vec`][__link12]|[`vec::LocalVec`][__link13]|
|UTF-16 text (`utf16` feature)|`strings::Utf16String`|`strings::LocalUtf16String`|
|Borrowed or owned value|[`Cow`][__link14]|[`LocalCow`][__link15]|
|Arena-aware Serde derive (`serde` feature)|`de::DeserializeIn`|`de::LocalDeserializeIn`|

Import arena-aware conversion and collection traits explicitly. For
example, use `use multitude::IntoIn as _;` or
`use multitude::LocalIntoIn as _;`, and import `CollectIn` or
`LocalCollectIn` from [`vec`][__link16] in the same way. The shared and local
counterparts both define `.into_in()` and `.collect_in()`. Glob-importing
both families in one scope, such as with `use multitude::*;` or
`use multitude::vec::*;`, makes those method calls ambiguous (`E0034`).

The families share [`Alloc<T>`][__link17] because that handle borrows the arena
and carries no chunk synchronization state of its own. It inherits `Send` and
`Sync` from `T`; `LocalArena::alloc` can therefore return a thread-mobile
handle even though the named `Local*` types cannot move between threads.
`LocalArena` never permits an `Arc`: moving or sharing an atomic owner would
not make a single-thread chunk provider or its non-atomic chunk counters
thread-safe.
The `bytes` and `bytesbuf` integrations are also exclusive to `Arena`.

Convenience constructors such as [`Arena::new`][__link18] and [`LocalArena::new`][__link19] use
defaults. Production services that supply application-owned resources should
use [`Arena::builder`][__link20] or [`LocalArena::builder`][__link21] and configure the backing
allocator and storage policy there.

## Local example

```rust
use multitude::LocalArena;

let arena = LocalArena::new();
let value = arena.alloc_rc(std::rc::Rc::new(42));
let clone = value.clone();
assert_eq!(**clone, 42);
```

See the complete [`local_arena`][__link22]
and [`local_serde`][__link23]
examples for thread-affine allocation and derived deserialization.

## Key properties

1. **Flexibility.** Four allocation styles coexist in the same arena: the
   arena-lifetime owning handle [`Alloc<T>`][__link24] plus three escape-capable
   smart pointers — the atomic [`Arc`][__link25], the non-atomic single-thread [`Rc`][__link26],
   and the unique-owner [`Box`][__link27] — each available for sized `T`, `str`, and
   `[T]`. See the [comparison table](#flexibility) for how they differ.

1. **Early Reclamation.** A chunk containing only escape-capable allocations
   is reclaimed when its last handle drops.

1. **Escaping Smart Pointers.** `Arc`, `Rc`, and `Box` can outlive the arena
   by retaining their chunk.

1. **Drop Support.** Owning handles run value destructors eagerly.

1. **Compact Smart Pointers.** `multitude`’s escape-capable smart pointers —
   [`Arc<T>`][__link28], [`Rc<T>`][__link29], and [`Box<T>`][__link30] — are **8 bytes** on
   64-bit for sized values, `str`, and `[T]`. Slice lengths live in a chunk
   prefix; vtable-metadata pointees, including trait objects and custom DSTs
   with trait-object tails, additionally carry one word. The arena-lifetime
   [`Alloc<T>`][__link31] handle is a single word for sized `T`; for `str` /
   `[T]` it is a fat reference (pointer + length), which costs nothing extra
   since it never escapes the arena and isn’t stored at scale.

1. **Growable Collections.** [`String`][__link32],
   [`Utf16String`][__link33], and [`Vec`][__link34] grow in arena
   storage.

1. **Dynamically-Sized Types.** Slices, strings, trait objects, and custom
   DSTs use the same ownership forms as sized values.

1. **Serde Support.** Values can be deserialized directly into arena-backed
   storage.

1. **Formatting.** [`format!`][__link35] writes formatted strings
   directly into arena storage.

1. **UTF-16 Support.** The `utf16` feature provides arena-backed UTF-16
   strings and formatting.

1. **`#![no_std]` Support.** The core allocator requires only `alloc`.

See [`BUMPALO.md`][__link36]
for a feature-by-feature comparison with [`bumpalo`][__link37].

## Performance

See [`PERF.md`][__link38]
for measured wall-clock timings of customer-facing scenarios, including
head-to-head comparisons against the system allocator, `bumpalo`, and
standard `serde_json` deserialization.

## Example

```rust
use multitude::Arena;

let arena = Arena::new();

// Cheap atomic reference-counted allocation of any user type.
struct Point { x: f64, y: f64 }
let p = arena.alloc_arc(Point { x: 3.0, y: 4.0 });
let p2 = p.clone();
assert_eq!(p.x, p2.x);

// Single-pointer immutable strings.
let name = arena.alloc_str_arc("Alice");
assert_eq!(&*name, "Alice");

// format! macro returning a String.
let greeting = multitude::strings::format!(in &arena, "Hello, {}!", "world");
assert_eq!(&*greeting, "Hello, world!");
```

## Flexibility

`multitude` offers four ways to allocate a value and own it over time. All
four can coexist in the same arena, dereference to the value, and run
`T::drop` **eagerly**; they differ in whether the handle can outlive the
arena, whether ownership is unique or shared, and whether the pointee has a
shared strong count. Each is available for sized `T`, `str`, and `[T]`;
behind the `dst` feature, the three smart-pointer forms also support
arbitrary DSTs.

||[`Alloc<T>`][__link39]|[`Box<T>`][__link40]|[`Rc<T>`][__link41]|[`Arc<T>`][__link42]|
|-|:--------:|:------:|:-----:|:------:|
|**Constructor family**|[`alloc`][__link43]|[`alloc_box`][__link44]|[`alloc_rc`][__link45]|[`alloc_arc`][__link46]|
|**Ownership**|unique|unique|shared (`Clone`)|shared (`Clone`)|
|**`&mut T` access**|✅|✅|when uniquely owned|when uniquely owned|
|**Can outlive the arena**|❌|✅|✅|✅|
|**Shared strong count**|none|none|non-atomic|atomic|
|**Cross-thread *sharing***|❌|❌|❌ (`!Send`)|✅ (`T: Send + Sync`)|
|**Width (64-bit)**|1 word (sized); fat ref for DSTs|8 bytes; 16 for vtable metadata|8 bytes; 16 for vtable metadata|8 bytes; 16 for vtable metadata|

The cheapest option is [`Alloc<T>`][__link47]: an owning handle whose lifetime
is tied to the arena — a single word for sized `T` (a fat pointer+length
reference for `str` / `[T]`). It pays no reference count and cannot
outlive the arena, but gives mutable access and runs the destructor when it
is dropped, making it the lowest-overhead ownership form when the lifetime
constraint is tolerable.

```rust
let arena = multitude::Arena::new();
let mut x = arena.alloc(42);
*x += 1;
assert_eq!(*x, 43);

// Strings and slices too:
let s = arena.alloc_str("hello");
let v = arena.alloc_slice_copy(&[1, 2, 3]);
assert_eq!(&*s, "hello");
assert_eq!(&*v, &[1, 2, 3]);
```

For values that must **outlive the arena**, use one of the three smart
pointers. They behave like the like-named `std` types while keeping common
sized, string, and slice handles to **8 bytes**. Trait-object handles carry
an additional vtable word. All three keep their hosting chunk alive until
the last handle drops.

[`Arc`][__link48] is reference-counted and shareable across threads:

```rust
use multitude::Arc;

let p: Arc<u32> = {
    let arena = multitude::Arena::new();
    arena.alloc_arc(42)
    // arena dropped here; `p` keeps its chunk alive
};
assert_eq!(*p, 42);

let arena = multitude::Arena::new();
let shared = arena.alloc_arc(7_u64);
let h = std::thread::spawn(move || *shared);
assert_eq!(7, h.join().unwrap());
```

[`Rc`][__link49] is the single-thread sibling of [`Arc`][__link50]: its reference count is
non-atomic, avoiding atomic operations and, for low-alignment values such as
`str` / `[u8]`, the atomic count’s alignment floor. Being
[`!Send`][__link51]/[`!Sync`][__link52], it places **no** `Send`/`Sync` bound on `T`,
so it can share thread-affine values (e.g. `Rc<RefCell<T>>`) that [`Arc`][__link53]
cannot.

```rust
use multitude::Rc;

let arena = multitude::Arena::new();
let a: Rc<u64> = arena.alloc_rc(42);
let b = a.clone();
assert_eq!(*a, *b);
```

[`Box`][__link54] is a unique owner that provides `&mut T` access, like
[`alloc::boxed::Box`][__link55] but backed by the arena:

```rust
let arena = multitude::Arena::new();
let mut v = arena.alloc_box(vec![1, 2, 3]);
v.push(4);
assert_eq!(*v, vec![1, 2, 3, 4]);
drop(v); // The vec drop runs here, freeing its heap buffer.
```

Although [`Arena`][__link56] itself is `!Sync`, it is [`Send`][__link57] when its allocator is:
an arena with no outstanding borrows can be moved between threads. Eligible handles can also
be moved independently; an [`Alloc`][__link58] remains borrowed from its arena, while
escape-capable smart pointers do not. For cross-thread *sharing* of an
individual value, allocate an [`Arc`][__link59] and `.clone()` it across threads.

## Collections

[`Vec`][__link60], [`String`][__link61], and [`Utf16String`][__link62] are growable collections that live in
the arena.

Additionally, you can use an arena as
the allocator for any type from the [`allocator-api2`][__link63] ecosystem
(including `hashbrown::HashMap`).

```rust
use multitude::Arena;
use multitude::vec::{CollectIn, Vec};

let arena = Arena::new();

let mut v = arena.alloc_vec::<i32>();
for i in 0..5 {
    v.push(i);
}

// CollectIn trait for iterator collection.
let squares: Vec<i32, _> = (1..=5).map(|i| i * i).collect_in(&arena);
assert_eq!(squares.as_slice(), &[1, 4, 9, 16, 25]);
```

### Freezing

[`String`][__link64] and [`Vec`][__link65] are designed as **transient
builders** — mutable, growable handles meant to be used briefly and then frozen.

Once you’re done building, you can **freeze them** into immutable smart pointers:

* [`String::into_boxed_str`][__link66] →
  [`Box<str>`][__link67] (**8 bytes**, thin), or `Box::from(string)`.
  The freeze is generally **O(1)** and reuses the existing buffer, with an
  **O(n)** move only when the buffer cannot be frozen in place. (Like any
  [`Box`][__link68], it is `Send`/`Sync` only when the allocator `A` is.)
* [`Vec::into_boxed_slice`][__link69] →
  [`Box<[T]>`][__link70] (**8 bytes**, thin), or `Box::from(vec)`.
  This is also generally an **O(1)** in-place operation, with an **O(n)**
  element move as the fallback. (Like any [`Box`][__link71], it is `Send`/`Sync` only
  when `T` and the allocator `A` are.)
* `Arc::from(vec)` / `Arc::from(string)` → [`Arc<[T]>`][__link72] /
  [`Arc<str>`][__link73], the shared, reference-counted freeze
  (mirroring `std`’s `From<Vec<T>> for Arc<[T]>`).
  `Rc::from(vec)` / `Rc::from(string)` provides the non-atomic equivalent.
* [`Vec::leak`][__link74] → `&mut [T]` (or `&*v.leak()` for `&[T]`)
  borrowed for the arena’s lifetime. When `T` does not need drop, this freeze is
  **O(1) and allocation-free** — the existing buffer is reinterpreted in
  place. Unlike the `Box`/`Arc` freezes, the slice does not outlive the arena.

The `Vec` freeze also reclaims any unused capacity left in the
buffer when the conditions allow it, so those bytes become available
for the next allocation.

```rust
use multitude::{Arena, Box};

let arena = Arena::new();

// Build phase: 40-byte builder on 64-bit targets, alive briefly.
let mut builder = arena.alloc_string();
builder.push_str("hello, ");
builder.push_str("world");

// Freeze for storage: an 8-byte single-pointer smart pointer, normally in place.
let stored: Box<str> = builder.into_boxed_str();
assert_eq!(&*stored, "hello, world");
```

Use this pattern whenever you’d be storing many strings or slices
long-term — the per-pointer savings (8 bytes for both strings and
slices) add up quickly across millions of items.

### Maps and Sets

With the `hashbrown` Cargo feature, [`Arena`][__link75] can directly back
[`hashbrown`][__link76] collections via
[`Arena::alloc_hash_map`][__link77], [`Arena::alloc_hash_map_with_capacity`][__link78],
[`Arena::alloc_set`][__link79], and [`Arena::alloc_set_with_capacity`][__link80]. The returned
`HashMap` / `HashSet` store their entries in arena chunks.

```rust
use multitude::Arena;

let arena = Arena::new();

let mut map = arena.alloc_hash_map::<u32, &str>();
map.insert(1, "one");
assert_eq!(map.get(&1), Some(&"one"));

let mut set = arena.alloc_set::<u32>();
set.insert(7);
assert!(set.contains(&7));
```

## Strings

`multitude` provides a family of arena-resident string types in the
[`strings`][__link81] module. The model is the same one used for arbitrary
values elsewhere in the crate — bump-allocation backed by a per-chunk
refcount — but specialized for UTF-8 / UTF-16 text and a compact
single-pointer representation.

There are two roles a string type can play:

1. **Smart pointers (immutable / owned).** Compact handles to string
   data already stored in the arena. They use a single-pointer (8
   bytes on 64-bit) layout — half the size of `&str`. They differ in
   how sharing and mutability work:
   
   |UTF-8|UTF-16|Sharing|Mutable|Notes|
   |-----|------|-------|-------|-----|
   |[`Arc<str>`][__link82]|`Arc<Utf16Str>`|atomic refcount; `Clone`, `Send + Sync` with a compatible allocator|no|cross-thread sharing|
   |[`Rc<str>`][__link83]|`Rc<Utf16Str>`|non-atomic refcount; `Clone`, `!Send + !Sync`|no|single-thread sharing|
   |[`Box<str>`][__link84]|`Box<Utf16Str>`|unique owner; `Send + Sync` with a compatible allocator (not `Clone`)|yes|drops eagerly|
   
   Like the other arena smart pointers, they keep their owning chunk
   alive via a refcount, so they can outlive the [`Arena`][__link85] they came
   from.

1. **Builders (mutable, growable).** [`String`][__link86] and
   [`Utf16String`][__link87] are transient growable
   buffers — 40-byte structs on 64-bit targets carrying a data pointer,
   length, capacity, freeze state, and arena reference. You build them up with
   `push_str` / `push` / [`format!`][__link88] /
   [`format_utf16!`][__link89], then **freeze** them
   into one of the smart pointers above:
   
   |Builder|Freeze method|Result|
   |-------|-------------|------|
   |[`String`][__link90]|[`into_boxed_str`][__link91]|[`Box<str>`][__link92]|
   |[`Utf16String`][__link93]|[`into_boxed_utf16_str`][__link94]|`Box<Utf16Str>`|
   
   Both freezes generally reuse the buffer in place (O(1)) and reclaim any
   unused capacity when they can. Buffers that cannot freeze in place fall
   back to an O(n) element move. The resulting string smart pointers remain compact,
   single-pointer handles.

UTF-16 support requires the `utf16` Cargo feature. Strict (validated)
UTF-16 only — lone surrogates are rejected. The UTF-16 types
interoperate with `widestring::Utf16Str` / `widestring::Utf16String`
for I/O and FFI bridging. UTF-16 length and capacity are counted in
`u16` elements (matching `widestring::Utf16Str::len()`).

### Example: UTF-8

```rust
use multitude::Arena;
use multitude::Box;

let arena = Arena::new();

// Single-pointer immutable strings.
let s = arena.alloc_str_arc("hello, world");
assert_eq!(&*s, "hello, world");

// Build incrementally and freeze:
let mut b = arena.alloc_string();
b.push_str("abc");
b.push_str("123");
let frozen: Box<str> = b.into_boxed_str();
assert_eq!(&*frozen, "abc123");

// format!-style:
let name = "Alice";
let greeting = multitude::strings::format!(in &arena, "Hello, {name}!");
assert_eq!(&*greeting, "Hello, Alice!");
```

### Example: UTF-16

```rust
use multitude::Arena;
use widestring::utf16str;

let arena = Arena::new();

// From a validated &Utf16Str literal:
let s = arena.alloc_utf16_str_arc(utf16str!("hello, world"));
assert_eq!(&*s, utf16str!("hello, world"));

// Or transcode from a &str:
let s2 = arena.alloc_utf16_str_arc_from_str("hello");
assert_eq!(&*s2, utf16str!("hello"));

// Build incrementally and freeze:
let mut b = arena.alloc_utf16_string();
b.push_str(utf16str!("abc"));
b.push_from_str("123");
let frozen = b.into_boxed_utf16_str();
assert_eq!(&*frozen, utf16str!("abc123"));

// format!-style:
let name = "Alice";
let greeting = multitude::strings::format_utf16!(in &arena, "Hello, {name}!");
assert_eq!(greeting.as_utf16_str(), utf16str!("Hello, Alice!"));
```

## Arena-Aware Deserialization

With the `serde_json` feature, derive [`de::DeserializeIn`][__link95] on types that
should place owned fields in the arena, then call an [`Arena`][__link96] convenience
method:

```rust
#[derive(multitude::de::DeserializeIn)]
struct Request {
    id: u64,
    name: multitude::Box<str>,
}

let arena = multitude::Arena::new();
let request: Request = arena.deserialize_json(r#"{"id":7,"name":"Ada"}"#)?;
assert_eq!(request.name.as_ref(), "Ada");
```

Ordinary [`serde::Deserialize`][__link97] and [`de::DeserializeIn`][__link98] are independent;
see the [`de`][__link99] module for field compatibility, third-party types, ownership
choices, limits, and custom implementations.

## Building DSTs

With the `dst` Cargo feature enabled, [`Arena`][__link100] exposes
[`Arena::alloc_dst_arc`][__link101], [`Arena::alloc_dst_rc`][__link102], and
[`Arena::alloc_dst_box`][__link103] (along with fallible and pinned variants) for
constructing values whose layout is only known at runtime (custom
DSTs, fat pointers, trait objects).

Each of these takes a [`Layout`][__link104], a
pointer-metadata value (e.g. a slice length, a `DynMetadata`), and
a closure that initializes the buffer through a typed fat pointer.
For most users, the [`dst-factory`][__link105] companion crate is the
recommended high-level driver; the low-level interface looks like:

```rust
use core::alloc::Layout;

use multitude::Arena;

let arena = Arena::new();

// Allocate a 5-byte slice in the arena as a `Box<[u8]>`.
let layout = Layout::array::<u8>(5).unwrap();
let b: multitude::Box<[u8]> = unsafe {
    arena.alloc_dst_box::<[u8]>(layout, 5, |fat: *mut [u8]| {
        let p = fat.cast::<u8>();
        for i in 0..5 {
            p.add(i).write(i as u8);
        }
    })
};
assert_eq!(&*b, &[0, 1, 2, 3, 4]);
```

Separately, sized [`Box`][__link106], [`Rc`][__link107], and [`Arc`][__link108] values can be converted with
their `unsize` methods and [`coerce!`][__link109]. The `ptr_meta` dependency supplies
targets for `dyn Any` and `dyn Error`, including auto-trait combinations,
without the `dst` feature. Custom traits require `dst` and
`#[multitude::dst::pointee]`; see [`coerce!`][__link110] for the exact boundary.
Any resulting vtable-metadata pointee carries an additional handle word,
including a custom DST with a trait-object tail.

## Crate Features

|Feature|Description|
|-------|-----------|
|`std` *(default)*|Enables [`std::io::Write`][__link111] on [`Vec<u8>`][__link112] for use with `write!`, `std::io::copy`, `serde_json::to_writer`, and similar. Disable for `#![no_std]` environments (the crate still requires `alloc`).|
|`stats`|Enables runtime instrumentation counters returned by `Arena::stats`. Disable for the tightest allocation throughput when you don’t need observability.|
|`serde`|Adds `Serialize` impls for arena strings and vectors, plus arena-aware deserialization through [`de::DeserializeIn`][__link113] and [`Arena::deserialize`][__link114]. With `serde + utf16`, also adds serialization for the UTF-16 types (transcoded to UTF-8 on the wire).|
|`serde_json`|Implies `serde` and adds [`Arena::deserialize_json`][__link115] convenience methods with trailing-input checks and optional resource limits.|
|`dst`|Enables the `dst` module for constructing true dynamically-sized types and trait objects in the arena via the `Arena::alloc_dst_*` families.|
|`utf16`|Adds a parallel UTF-16 string surface (`Arc<Utf16Str>`, `Box<Utf16Str>`, [`Utf16String`][__link116], and [`format_utf16!`][__link117]) backed by the [`widestring`][__link118] crate. Lengths are counted in `u16` elements.|
|`zerocopy`|Provides [`ZerocopyView`][__link119] for safe zero-initialized allocation of types implementing [`zerocopy::FromZeros`][__link120]. Access via [`Arena::zerocopy()`][__link121].|
|`bytemuck`|Provides [`BytemuckView`][__link122] for safe zero-initialized allocation of types implementing [`bytemuck::Zeroable`][__link123]. Access via [`Arena::bytemuck()`][__link124].|
|`bytes`|Adds [`From`][__link125] conversions from [`Arc<[u8]>`][__link126] and [`Arc<str>`][__link127] into [`bytes::Bytes`][__link128], enabling zero-copy integration with the Tokio / Hyper async ecosystem.|
|`bytesbuf`|Implements [`bytesbuf::mem::Memory`][__link129] directly on [`Arena`][__link130], so that [`BytesBuf`][__link131] buffers can be backed by arena chunks. Implies `std`.|
|`hashbrown`|Lets [`Arena`][__link132] back [`hashbrown`][__link133] collections via [`Arena::alloc_hash_map`][__link134], [`Arena::alloc_hash_map_with_capacity`][__link135], [`Arena::alloc_set`][__link136], and [`Arena::alloc_set_with_capacity`][__link137].|


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/multitude">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQb5Y6Q9qQFK_QbZNV4x448wD8by1k6zFf0074bDirbYX_uoXNhZIaCaGJ5dGVtdWNrZjEuMjUuMoJlYnl0ZXNmMS4xMi4xgmhieXRlc2J1ZmYwLjE2LjCCaW11bHRpdHVkZWYwLjE2LjCCZXNlcmRlZzEuMC4yMjiCaHplcm9jb3B5ZjAuOC42Mw
 [__link0]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link1]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link10]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link100]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link101]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_dst_arc
 [__link102]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_dst_rc
 [__link103]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_dst_box
 [__link104]: https://doc.rust-lang.org/stable/core/?search=alloc::Layout
 [__link105]: https://crates.io/crates/dst-factory
 [__link106]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link107]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link108]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link109]: `coerce!`
 [__link11]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::LocalString
 [__link110]: `coerce!`
 [__link111]: https://doc.rust-lang.org/stable/std/?search=io::Write
 [__link112]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec
 [__link113]: https://docs.rs/multitude/0.16.0/multitude/?search=de::DeserializeIn
 [__link114]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::deserialize
 [__link115]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::deserialize_json
 [__link116]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String
 [__link117]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::format_utf16
 [__link118]: https://crates.io/crates/widestring
 [__link119]: https://docs.rs/multitude/0.16.0/multitude/?search=zerocopy::ZerocopyView
 [__link12]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec
 [__link120]: https://docs.rs/zerocopy/0.8.63/zerocopy/?search=FromZeros
 [__link121]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::zerocopy
 [__link122]: https://docs.rs/multitude/0.16.0/multitude/?search=bytemuck::BytemuckView
 [__link123]: https://docs.rs/bytemuck/1.25.2/bytemuck/?search=Zeroable
 [__link124]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::bytemuck
 [__link125]: https://doc.rust-lang.org/stable/std/convert/trait.From.html
 [__link126]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link127]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link128]: https://docs.rs/bytes/1.12.1/bytes/?search=Bytes
 [__link129]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=mem::Memory
 [__link13]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::LocalVec
 [__link130]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link131]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesBuf
 [__link132]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link133]: https://crates.io/crates/hashbrown
 [__link134]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_hash_map
 [__link135]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_hash_map_with_capacity
 [__link136]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_set
 [__link137]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_set_with_capacity
 [__link14]: https://docs.rs/multitude/0.16.0/multitude/?search=Cow
 [__link15]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalCow
 [__link16]: https://docs.rs/multitude/0.16.0/multitude/vec/index.html
 [__link17]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link18]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::new
 [__link19]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalArena::new
 [__link2]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalArena
 [__link20]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::builder
 [__link21]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalArena::builder
 [__link22]: https://github.com/microsoft/oxidizer/blob/main/crates/multitude/examples/local_arena.rs
 [__link23]: https://github.com/microsoft/oxidizer/blob/main/crates/multitude/examples/local_serde.rs
 [__link24]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link25]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link26]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link27]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link28]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link29]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link3]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link30]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link31]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link32]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link33]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String
 [__link34]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec
 [__link35]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::format
 [__link36]: https://github.com/microsoft/oxidizer/blob/main/crates/multitude/docs/BUMPALO.md
 [__link37]: https://crates.io/crates/bumpalo
 [__link38]: https://github.com/microsoft/oxidizer/blob/main/crates/multitude/docs/PERF.md
 [__link39]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link4]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalArena
 [__link40]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link41]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link42]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link43]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc
 [__link44]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_box
 [__link45]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_rc
 [__link46]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_arc
 [__link47]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link48]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link49]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link5]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link50]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link51]: https://doc.rust-lang.org/stable/std/marker/trait.Send.html
 [__link52]: https://doc.rust-lang.org/stable/std/marker/trait.Sync.html
 [__link53]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link54]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link55]: https://doc.rust-lang.org/stable/alloc/?search=boxed::Box
 [__link56]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link57]: https://doc.rust-lang.org/stable/std/marker/trait.Send.html
 [__link58]: https://docs.rs/multitude/0.16.0/multitude/?search=Alloc
 [__link59]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link6]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalBox
 [__link60]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec
 [__link61]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link62]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String
 [__link63]: https://crates.io/crates/allocator-api2
 [__link64]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link65]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec
 [__link66]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String::into_boxed_str
 [__link67]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link68]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link69]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec::into_boxed_slice
 [__link7]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link70]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link71]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link72]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link73]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link74]: https://docs.rs/multitude/0.16.0/multitude/?search=vec::Vec::leak
 [__link75]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link76]: https://crates.io/crates/hashbrown
 [__link77]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_hash_map
 [__link78]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_hash_map_with_capacity
 [__link79]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_set
 [__link8]: https://docs.rs/multitude/0.16.0/multitude/?search=LocalRc
 [__link80]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena::alloc_set_with_capacity
 [__link81]: https://docs.rs/multitude/0.16.0/multitude/strings/index.html
 [__link82]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link83]: https://docs.rs/multitude/0.16.0/multitude/?search=Rc
 [__link84]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link85]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link86]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link87]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String
 [__link88]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::format
 [__link89]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::format_utf16
 [__link9]: https://docs.rs/multitude/0.16.0/multitude/?search=Arc
 [__link90]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String
 [__link91]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::String::into_boxed_str
 [__link92]: https://docs.rs/multitude/0.16.0/multitude/?search=Box
 [__link93]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String
 [__link94]: https://docs.rs/multitude/0.16.0/multitude/?search=strings::Utf16String::into_boxed_utf16_str
 [__link95]: https://docs.rs/multitude/0.16.0/multitude/?search=de::DeserializeIn
 [__link96]: https://docs.rs/multitude/0.16.0/multitude/?search=Arena
 [__link97]: https://docs.rs/serde/1.0.228/serde/?search=Deserialize
 [__link98]: https://docs.rs/multitude/0.16.0/multitude/?search=de::DeserializeIn
 [__link99]: https://docs.rs/multitude/0.16.0/multitude/de/index.html
