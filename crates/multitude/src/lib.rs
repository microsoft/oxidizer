// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![allow(
    clippy::multiple_unsafe_ops_per_block,
    clippy::allow_attributes,
    reason = "throughout this crate, related unsafe operations are intentionally grouped under a single safety invariant; `#[allow]` is preferred over `#[expect]` for attributes that expand inside macro bodies (the lint may or may not fire in any given instantiation)"
)]

//! Fast and flexible arena-based bump allocator.
//!
//! `multitude` allocates phase-oriented values from chunks and reclaims their
//! storage in bulk. Escape-capable handles can retain and reclaim individual
//! chunks independently.
//!
//! # Arena families
//!
//! [`Arena`] is the multithreaded family. It can hold atomic [`Arc`] owners and
//! can move between threads when its backing allocator supports that move.
//! [`LocalArena`] is the single-threaded family for thread-affine workloads.
//! The named `Local*` arena, builder, collection, and handle types are neither
//! `Send` nor `Sync`, even when their contained values implement those traits.
//!
//! | Capability | `Arena` family | `LocalArena` family |
//! |---|---|---|
//! | Arena | [`Arena`] | [`LocalArena`] |
//! | Unique escaping owner | [`Box<T>`](Box) | [`LocalBox<T>`](LocalBox) |
//! | Non-atomic shared owner | [`Rc<T>`](Rc) | [`LocalRc<T>`](LocalRc) |
//! | Atomic shared owner | [`Arc<T>`](Arc) | not provided |
//! | Growable UTF-8 text | [`strings::String`] | [`strings::LocalString`] |
//! | Growable vector | [`vec::Vec`] | [`vec::LocalVec`] |
#![cfg_attr(
    any(test, feature = "utf16"),
    doc = "| UTF-16 text (`utf16` feature) | [`strings::Utf16String`] | [`strings::LocalUtf16String`] |"
)]
#![cfg_attr(
    not(any(test, feature = "utf16")),
    doc = "| UTF-16 text (`utf16` feature) | `strings::Utf16String` | `strings::LocalUtf16String` |"
)]
//! | Borrowed or owned value | [`Cow`] | [`LocalCow`] |
#![cfg_attr(
    any(test, feature = "serde"),
    doc = "| Arena-aware Serde derive (`serde` feature) | [`de::DeserializeIn`](derive@de::DeserializeIn) | [`de::LocalDeserializeIn`](derive@de::LocalDeserializeIn) |"
)]
#![cfg_attr(
    not(any(test, feature = "serde")),
    doc = "| Arena-aware Serde derive (`serde` feature) | `de::DeserializeIn` | `de::LocalDeserializeIn` |"
)]
//!
//! Import arena-aware conversion and collection traits explicitly. For
//! example, use `use multitude::IntoIn as _;` or
//! `use multitude::LocalIntoIn as _;`, and import `CollectIn` or
//! `LocalCollectIn` from [`vec`] in the same way. The shared and local
//! counterparts both define `.into_in()` and `.collect_in()`. Glob-importing
//! both families in one scope, such as with `use multitude::*;` or
//! `use multitude::vec::*;`, makes those method calls ambiguous (`E0034`).
//!
//! The families share [`Alloc<T>`](Alloc) because that handle borrows the arena
//! and carries no chunk synchronization state of its own. It inherits `Send` and
//! `Sync` from `T`; `LocalArena::alloc` can therefore return a thread-mobile
//! handle even though the named `Local*` types cannot move between threads.
//! Unlike [`Arena`], `LocalArena` does not provide a chunk-backed
//! `multitude::Arc` owner. It can still store a `std::sync::Arc` as a value.
//! The `bytes` and `bytesbuf` integrations are also exclusive to `Arena`.
//!
//! Convenience constructors such as [`Arena::new`] and [`LocalArena::new`] use
//! defaults. Production services that supply application-owned resources should
//! use [`Arena::builder`] or [`LocalArena::builder`] and configure the backing
//! allocator and storage policy there.
//!
//! # Local example
//!
//! ```
//! use multitude::LocalArena;
//!
//! let arena = LocalArena::new();
//! let value = arena.alloc_rc(42);
//! let clone = value.clone();
//! assert_eq!(*clone, 42);
//! ```
//!
//! See the complete [`local_arena`](https://github.com/microsoft/oxidizer/blob/main/crates/multitude/examples/local_arena.rs)
//! and [`local_serde`](https://github.com/microsoft/oxidizer/blob/main/crates/multitude/examples/local_serde.rs)
//! examples for thread-affine allocation and derived deserialization.
//!
//! # Key properties
//!
//! 1. **Flexibility.** Four allocation styles coexist in the same arena: the
//!    arena-lifetime owning handle [`Alloc<T>`](Alloc) plus three escape-capable
//!    smart pointers — the atomic [`Arc`], the non-atomic single-thread [`Rc`],
//!    and the unique-owner [`Box`] — each available for sized `T`, `str`, and
//!    `[T]`. See the [comparison table](#flexibility) for how they differ.
//!
//! 2. **Early Reclamation.** A chunk containing only escape-capable allocations
//!    is reclaimed when its last handle drops.
//!
//! 3. **Escaping Smart Pointers.** `Arc`, `Rc`, and `Box` can outlive the arena
//!    by retaining their chunk.
//!
//! 4. **Drop Support.** Owning handles run value destructors eagerly.
//!
//! 5. **Compact Smart Pointers.** `multitude`'s escape-capable smart pointers —
//!    [`Arc<T>`](Arc), [`Rc<T>`](Rc), and [`Box<T>`](Box) — are **8 bytes** on
//!    64-bit for sized values, `str`, and `[T]`. Slice lengths live in a chunk
//!    prefix; vtable-metadata pointees, including trait objects and custom DSTs
//!    with trait-object tails, additionally carry one word. The arena-lifetime
//!    [`Alloc<T>`](Alloc) handle is a single word for sized `T`; for `str` /
//!    `[T]` it is a fat reference (pointer + length), which costs nothing extra
//!    since it never escapes the arena and isn't stored at scale.
//!
//! 6. **Growable Collections.** [`String`](strings::String),
//!    [`Utf16String`](strings::Utf16String), and [`Vec`](vec::Vec) grow in arena
//!    storage.
//!
//! 7. **Dynamically-Sized Types.** Slices, strings, trait objects, and custom
//!    DSTs use the same ownership forms as sized values.
//!
//! 8. **Serde Support.** Values can be deserialized directly into arena-backed
//!    storage.
//!
//! 9. **Formatting.** [`format!`](strings::format!) writes formatted strings
//!    directly into arena storage.
//!
//! 10. **UTF-16 Support.** The `utf16` feature provides arena-backed UTF-16
//!     strings and formatting.
//!
//! 11. **`#![no_std]` Support.** The core allocator requires only `alloc`.
//!
//! See [`BUMPALO.md`](https://github.com/microsoft/oxidizer/blob/main/crates/multitude/docs/BUMPALO.md)
//! for a feature-by-feature comparison with [`bumpalo`](https://crates.io/crates/bumpalo).
//!
//! # Performance
//!
//! See [`PERF.md`](https://github.com/microsoft/oxidizer/blob/main/crates/multitude/docs/PERF.md)
//! for measured wall-clock timings of customer-facing scenarios, including
//! head-to-head comparisons against the system allocator, `bumpalo`, and
//! standard `serde_json` deserialization.
//!
//! # Example
//!
//! ```
//! use multitude::Arena;
//!
//! let arena = Arena::new();
//!
//! // Cheap atomic reference-counted allocation of any user type.
//! struct Point { x: f64, y: f64 }
//! let p = arena.alloc_arc(Point { x: 3.0, y: 4.0 });
//! let p2 = p.clone();
//! assert_eq!(p.x, p2.x);
//!
//! // Single-pointer immutable strings.
//! let name = arena.alloc_str_arc("Alice");
//! assert_eq!(&*name, "Alice");
//!
//! // format! macro returning a String.
//! let greeting = multitude::strings::format!(in &arena, "Hello, {}!", "world");
//! assert_eq!(&*greeting, "Hello, world!");
//! ```
//!
//! # Flexibility
//!
//! `multitude` offers four ways to allocate a value and own it over time. All
//! four can coexist in the same arena, dereference to the value, and run
//! `T::drop` **eagerly**; they differ in whether the handle can outlive the
//! arena, whether ownership is unique or shared, and whether the pointee has a
//! shared strong count. Each is available for sized `T`, `str`, and `[T]`;
//! behind the `dst` feature, the three smart-pointer forms also support
//! arbitrary DSTs.
//!
//! | | [`Alloc<T>`](Alloc) | [`Box<T>`](Box) | [`Rc<T>`](Rc) | [`Arc<T>`](Arc) |
//! |---|:---:|:---:|:---:|:---:|
//! | **Constructor family** | [`alloc`](Arena::alloc) | [`alloc_box`](Arena::alloc_box) | [`alloc_rc`](Arena::alloc_rc) | [`alloc_arc`](Arena::alloc_arc) |
//! | **Ownership** | unique | unique | shared (`Clone`) | shared (`Clone`) |
//! | **`&mut T` access** | ✅ | ✅ | when uniquely owned | when uniquely owned |
//! | **Can outlive the arena** | ❌ | ✅ | ✅ | ✅ |
//! | **Shared strong count** | none | none | non-atomic | atomic |
//! | **Cross-thread *sharing*** | ✅ for scoped `&Alloc<T>` when `T: Sync` | ❌ (detached owner) | ❌ (`!Send`) | ✅ (`T: Send + Sync`) |
//! | **Width (64-bit)** | 1 word (sized); fat ref for DSTs | 8 bytes; 16 for vtable metadata | 8 bytes; 16 for vtable metadata | 8 bytes; 16 for vtable metadata |
//!
//! The cheapest option is [`Alloc<T>`](Alloc): an owning handle whose lifetime
//! is tied to the arena — a single word for sized `T` (a fat pointer+length
//! reference for `str` / `[T]`). It pays no reference count and cannot
//! outlive the arena, but gives mutable access and runs the destructor when it
//! is dropped, making it the lowest-overhead ownership form when the lifetime
//! constraint is tolerable.
//!
//! ```
//! let arena = multitude::Arena::new();
//! let mut x = arena.alloc(42);
//! *x += 1;
//! assert_eq!(*x, 43);
//!
//! // Strings and slices too:
//! let s = arena.alloc_str("hello");
//! let v = arena.alloc_slice_copy(&[1, 2, 3]);
//! assert_eq!(&*s, "hello");
//! assert_eq!(&*v, &[1, 2, 3]);
//! ```
//!
//! For values that must **outlive the arena**, use one of the three smart
//! pointers. They behave like the like-named `std` types while keeping common
//! sized, string, and slice handles to **8 bytes**. Trait-object handles carry
//! an additional vtable word. All three keep their hosting chunk alive until
//! the last handle drops.
//!
//! [`Arc`] is reference-counted and shareable across threads:
//!
//! ```
//! use multitude::Arc;
//!
//! let p: Arc<u32> = {
//!     let arena = multitude::Arena::new();
//!     arena.alloc_arc(42)
//!     // arena dropped here; `p` keeps its chunk alive
//! };
//! assert_eq!(*p, 42);
//!
//! let arena = multitude::Arena::new();
//! let shared = arena.alloc_arc(7_u64);
//! let h = std::thread::spawn(move || *shared);
//! assert_eq!(7, h.join().unwrap());
//! ```
//!
//! [`Rc`] is the single-thread sibling of [`Arc`]: its reference count is
//! non-atomic, avoiding atomic operations and, for low-alignment values such as
//! `str` / `[u8]`, the atomic count's alignment floor. Being
//! [`!Send`](Send)/[`!Sync`](Sync), it places **no** `Send`/`Sync` bound on `T`,
//! so it can share thread-affine values (e.g. `Rc<RefCell<T>>`) that [`Arc`]
//! cannot.
//!
//! ```
//! use multitude::Rc;
//!
//! let arena = multitude::Arena::new();
//! let a: Rc<u64> = arena.alloc_rc(42);
//! let b = a.clone();
//! assert_eq!(*a, *b);
//! ```
//!
//! [`Box`] is a unique owner that provides `&mut T` access, like
//! [`alloc::boxed::Box`] but backed by the arena:
//!
//! ```
//! let arena = multitude::Arena::new();
//! let mut v = arena.alloc_box(vec![1, 2, 3]);
//! v.push(4);
//! assert_eq!(*v, vec![1, 2, 3, 4]);
//! drop(v); // The vec drop runs here, freeing its heap buffer.
//! ```
//!
//! Although [`Arena`] itself is `!Sync`, it is [`Send`] when its allocator is:
//! an arena with no outstanding borrows can be moved between threads. Eligible
//! handles can also be moved independently; an [`Alloc`] remains borrowed from
//! its arena, while escape-capable smart pointers do not. A shared `&Alloc<T>`
//! can be used across threads when `T: Sync` and all uses remain within the
//! arena borrow. To clone a detached owner for cross-thread sharing, allocate
//! an [`Arc`] and clone it across threads.
//!
//! # Collections
//!
//! [`Vec`](vec::Vec), [`String`](strings::String), and [`Utf16String`](strings::Utf16String) are growable collections that live in
//! the arena.
//!
//! Additionally, you can use an arena as
//! the allocator for any type from the [`allocator-api2`](https://crates.io/crates/allocator-api2) ecosystem
//! (including `hashbrown::HashMap`).
//!
//! ```
//! use multitude::Arena;
//! use multitude::vec::{CollectIn, Vec};
//!
//! let arena = Arena::new();
//!
//! let mut v = arena.alloc_vec::<i32>();
//! for i in 0..5 {
//!     v.push(i);
//! }
//!
//! // CollectIn trait for iterator collection.
//! let squares: Vec<i32, _> = (1..=5).map(|i| i * i).collect_in(&arena);
//! assert_eq!(squares.as_slice(), &[1, 4, 9, 16, 25]);
//! ```
//!
//! ## Freezing
//!
//! [`String`](strings::String) and [`Vec`](vec::Vec) are designed as **transient
//! builders** — mutable, growable handles meant to be used briefly and then frozen.
//!
//! Once you're done building, you can **freeze them** into immutable smart pointers:
//!
//! - [`String::into_boxed_str`](strings::String::into_boxed_str) →
//!   [`Box<str>`](crate::Box) (**8 bytes**, thin), or `Box::from(string)`.
//!   The freeze is generally **O(1)** and reuses the existing buffer, with an
//!   **O(n)** move only when the buffer cannot be frozen in place. (Like any
//!   [`Box`], it is `Send`/`Sync` only when the allocator `A` is.)
//! - [`Vec::into_boxed_slice`](vec::Vec::into_boxed_slice) →
//!   [`Box<[T]>`](crate::Box) (**8 bytes**, thin), or `Box::from(vec)`.
//!   This is also generally an **O(1)** in-place operation, with an **O(n)**
//!   element move as the fallback. (Like any [`Box`], it is `Send`/`Sync` only
//!   when `T` and the allocator `A` are.)
//! - `Arc::from(vec)` / `Arc::from(string)` → [`Arc<[T]>`](crate::Arc) /
//!   [`Arc<str>`](crate::Arc), the shared, reference-counted freeze
//!   (mirroring `std`'s `From<Vec<T>> for Arc<[T]>`).
//!   `Rc::from(vec)` / `Rc::from(string)` provides the non-atomic equivalent.
//! - [`Vec::leak`](vec::Vec::leak) → `&mut [T]` (or `&*v.leak()` for `&[T]`)
//!   borrowed for the arena's lifetime. When `T` does not need drop, this freeze is
//!   **O(1) and allocation-free** — the existing buffer is reinterpreted in
//!   place. Unlike the `Box`/`Arc` freezes, the slice does not outlive the arena.
//!
//! The `Vec` freeze also reclaims any unused capacity left in the
//! buffer when the conditions allow it, so those bytes become available
//! for the next allocation.
//!
//! ```
//! use multitude::{Arena, Box};
//!
//! let arena = Arena::new();
//!
//! // Build phase: 40-byte builder on 64-bit targets, alive briefly.
//! let mut builder = arena.alloc_string();
//! builder.push_str("hello, ");
//! builder.push_str("world");
//!
//! // Freeze for storage: an 8-byte single-pointer smart pointer, normally in place.
//! let stored: Box<str> = builder.into_boxed_str();
//! assert_eq!(&*stored, "hello, world");
//! ```
//!
//! Use this pattern whenever you'd be storing many strings or slices
//! long-term — the per-pointer savings (8 bytes for both strings and
//! slices) add up quickly across millions of items.
//!
//! ## Maps and Sets
//!
//! With the `hashbrown` Cargo feature, [`Arena`] can directly back
//! [`hashbrown`](https://crates.io/crates/hashbrown) collections via
//! [`Arena::alloc_hash_map`], [`Arena::alloc_hash_map_with_capacity`],
//! [`Arena::alloc_set`], and [`Arena::alloc_set_with_capacity`]. The returned
//! `HashMap` / `HashSet` store their entries in arena chunks.
//!
//! ```
//! # #[cfg(feature = "hashbrown")] {
//! use multitude::Arena;
//!
//! let arena = Arena::new();
//!
//! let mut map = arena.alloc_hash_map::<u32, &str>();
//! map.insert(1, "one");
//! assert_eq!(map.get(&1), Some(&"one"));
//!
//! let mut set = arena.alloc_set::<u32>();
//! set.insert(7);
//! assert!(set.contains(&7));
//! # }
//! ```
//!
//! # Strings
//!
//! `multitude` provides a family of arena-resident string types in the
//! [`strings`] module. The model is the same one used for arbitrary
//! values elsewhere in the crate — bump-allocation backed by a per-chunk
//! refcount — but specialized for UTF-8 / UTF-16 text and a compact
//! single-pointer representation.
//!
//! There are two roles a string type can play:
//!
//! 1. **Smart pointers (immutable / owned).** Compact handles to string
//!    data already stored in the arena. They use a single-pointer (8
//!    bytes on 64-bit) layout — half the size of `&str`. They differ in
//!    how sharing and mutability work:
//!
//!    | UTF-8 | UTF-16 | Sharing | Mutable | Notes |
//!    |---|---|---|---|---|
//!    | [`Arc<str>`](crate::Arc) | `Arc<Utf16Str>` | atomic refcount; `Clone`, `Send + Sync` with a compatible allocator | no | cross-thread sharing |
//!    | [`Rc<str>`](crate::Rc) | `Rc<Utf16Str>` | non-atomic refcount; `Clone`, `!Send + !Sync` | no | single-thread sharing |
//!    | [`Box<str>`](crate::Box) | `Box<Utf16Str>` | unique owner; `Send + Sync` with a compatible allocator (not `Clone`) | yes | drops eagerly |
//!
//!    Like the other arena smart pointers, they keep their owning chunk
//!    alive via a refcount, so they can outlive the [`Arena`] they came
//!    from.
//!
//! 2. **Builders (mutable, growable).** [`String`](strings::String) and
//!    [`Utf16String`](strings::Utf16String) are transient growable
//!    buffers — 40-byte structs on 64-bit targets carrying a data pointer,
//!    length, capacity, freeze state, and arena reference. You build them up with
//!    `push_str` / `push` / [`format!`](strings::format!) /
//!    [`format_utf16!`](strings::format_utf16!), then **freeze** them
//!    into one of the smart pointers above:
//!
//!    | Builder | Freeze method | Result |
//!    |---|---|---|
//!    | [`String`](strings::String) | [`into_boxed_str`](strings::String::into_boxed_str) | [`Box<str>`](crate::Box) |
//!    | [`Utf16String`](strings::Utf16String) | [`into_boxed_utf16_str`](strings::Utf16String::into_boxed_utf16_str) | `Box<Utf16Str>` |
//!
//!    Both freezes generally reuse the buffer in place (O(1)) and reclaim any
//!    unused capacity when they can. Buffers that cannot freeze in place fall
//!    back to an O(n) element move. The resulting string smart pointers remain compact,
//!    single-pointer handles.
//!
//! UTF-16 support requires the `utf16` Cargo feature. Strict (validated)
//! UTF-16 only — lone surrogates are rejected. The UTF-16 types
//! interoperate with `widestring::Utf16Str` / `widestring::Utf16String`
//! for I/O and FFI bridging. UTF-16 length and capacity are counted in
//! `u16` elements (matching `widestring::Utf16Str::len()`).
//!
//! ## Example: UTF-8
//!
//! ```
//! use multitude::Arena;
//! use multitude::Box;
//!
//! let arena = Arena::new();
//!
//! // Single-pointer immutable strings.
//! let s = arena.alloc_str_arc("hello, world");
//! assert_eq!(&*s, "hello, world");
//!
//! // Build incrementally and freeze:
//! let mut b = arena.alloc_string();
//! b.push_str("abc");
//! b.push_str("123");
//! let frozen: Box<str> = b.into_boxed_str();
//! assert_eq!(&*frozen, "abc123");
//!
//! // format!-style:
//! let name = "Alice";
//! let greeting = multitude::strings::format!(in &arena, "Hello, {name}!");
//! assert_eq!(&*greeting, "Hello, Alice!");
//! ```
//!
//! ## Example: UTF-16
//!
//! ```
//! # #[cfg(feature = "utf16")] {
//! use multitude::Arena;
//! use widestring::utf16str;
//!
//! let arena = Arena::new();
//!
//! // From a validated &Utf16Str literal:
//! let s = arena.alloc_utf16_str_arc(utf16str!("hello, world"));
//! assert_eq!(&*s, utf16str!("hello, world"));
//!
//! // Or transcode from a &str:
//! let s2 = arena.alloc_utf16_str_arc_from_str("hello");
//! assert_eq!(&*s2, utf16str!("hello"));
//!
//! // Build incrementally and freeze:
//! let mut b = arena.alloc_utf16_string();
//! b.push_str(utf16str!("abc"));
//! b.push_from_str("123");
//! let frozen = b.into_boxed_utf16_str();
//! assert_eq!(&*frozen, utf16str!("abc123"));
//!
//! // format!-style:
//! let name = "Alice";
//! let greeting = multitude::strings::format_utf16!(in &arena, "Hello, {name}!");
//! assert_eq!(greeting.as_utf16_str(), utf16str!("Hello, Alice!"));
//! # }
//! ```
//!
//! # Arena-Aware Deserialization
//!
//! With the `serde_json` feature, derive [`de::DeserializeIn`] on types that
//! should place owned fields in the arena, then call an [`Arena`] convenience
//! method:
//!
//! ```
//! # #[cfg(feature = "serde_json")]
//! # fn main() -> Result<(), serde_json::Error> {
//! #[derive(multitude::de::DeserializeIn)]
//! struct Request {
//!     id: u64,
//!     name: multitude::Box<str>,
//! }
//!
//! let arena = multitude::Arena::new();
//! let request: Request = arena.deserialize_json(r#"{"id":7,"name":"Ada"}"#)?;
//! assert_eq!(request.name.as_ref(), "Ada");
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "serde_json"))]
//! # fn main() {}
//! ```
//!
//! Ordinary [`serde::Deserialize`] and [`de::DeserializeIn`] are independent;
//! see the [`de`] module for field compatibility, third-party types, ownership
//! choices, limits, and custom implementations.
//!
//! # Building DSTs
//!
//! With the `dst` Cargo feature enabled, [`Arena`] exposes
//! [`Arena::alloc_dst_arc`], [`Arena::alloc_dst_rc`], and
//! [`Arena::alloc_dst_box`] (along with fallible and pinned variants) for
//! constructing values whose layout is only known at runtime (custom
//! DSTs, fat pointers, trait objects).
//!
//! Each of these takes a [`Layout`](core::alloc::Layout), a
//! pointer-metadata value (e.g. a slice length, a `DynMetadata`), and
//! a closure that initializes the buffer through a typed fat pointer.
//! For most users, the [`dst-factory`](https://crates.io/crates/dst-factory) companion crate is the
//! recommended high-level driver; the low-level interface looks like:
//!
//! ```
//! # #[cfg(feature = "dst")] {
//! use core::alloc::Layout;
//!
//! use multitude::Arena;
//!
//! let arena = Arena::new();
//!
//! // Allocate a 5-byte slice in the arena as a `Box<[u8]>`.
//! let layout = Layout::array::<u8>(5).unwrap();
//! let b: multitude::Box<[u8]> = unsafe {
//!     arena.alloc_dst_box::<[u8]>(layout, 5, |fat: *mut [u8]| {
//!         let p = fat.cast::<u8>();
//!         for i in 0..5 {
//!             p.add(i).write(i as u8);
//!         }
//!     })
//! };
//! assert_eq!(&*b, &[0, 1, 2, 3, 4]);
//! # }
//! ```
//!
//! Separately, sized [`Box`], [`Rc`], and [`Arc`] values can be converted with
//! their `unsize` methods and [`coerce!`]. The `ptr_meta` dependency supplies
//! targets for `dyn Any` and `dyn Error`, including auto-trait combinations,
//! without the `dst` feature. Custom traits require `dst` and
//! `#[multitude::dst::pointee]`; see [`coerce!`] for the exact boundary.
//! Any resulting vtable-metadata pointee carries an additional handle word,
//! including a custom DST with a trait-object tail.
//!
//! # Crate Features
//!
//! | Feature | Description |
//! |---------|-------------|
//! | `std` *(default)* | Enables [`std::io::Write`] on [`Vec<u8>`](vec::Vec) for use with `write!`, `std::io::copy`, `serde_json::to_writer`, and similar. Disable for `#![no_std]` environments (the crate still requires `alloc`). |
//! | `stats` | Enables runtime instrumentation counters returned by `Arena::stats`. Disable for the tightest allocation throughput when you don't need observability. |
//! | `serde` | Adds `Serialize` impls for arena strings and vectors, plus arena-aware deserialization through `DeserializeIn` and `Arena::deserialize`. With `serde + utf16`, also adds serialization for the UTF-16 types (transcoded to UTF-8 on the wire). |
//! | `serde_json` | Implies `serde` and adds [`Arena::deserialize_json`] convenience methods with trailing-input checks and optional resource limits. |
//! | `dst` | Enables the `dst` module for constructing true dynamically-sized types and trait objects in the arena via the `Arena::alloc_dst_*` families. |
//! | `utf16` | Adds a parallel UTF-16 string surface (`Arc<Utf16Str>`, `Box<Utf16Str>`, `Utf16String`, and `format_utf16!`) backed by the [`widestring`](https://crates.io/crates/widestring) crate. Lengths are counted in `u16` elements. |
//! | `zerocopy` | Provides [`ZerocopyView`](zerocopy::ZerocopyView) for safe zero-initialized allocation of types implementing [`zerocopy::FromZeros`](::zerocopy::FromZeros). Access via [`Arena::zerocopy()`]. |
//! | `bytemuck` | Provides [`BytemuckView`](bytemuck::BytemuckView) for safe zero-initialized allocation of types implementing [`bytemuck::Zeroable`](::bytemuck::Zeroable). Access via [`Arena::bytemuck()`]. |
//! | `bytes` | Adds [`From`] conversions from [`Arc<[u8]>`](Arc) and [`Arc<str>`](Arc) into [`bytes::Bytes`](::bytes::Bytes), enabling zero-copy integration with the Tokio / Hyper async ecosystem. |
//! | `bytesbuf` | Implements [`bytesbuf::mem::Memory`](::bytesbuf::mem::Memory) directly on [`Arena`], so that [`BytesBuf`](::bytesbuf::BytesBuf) buffers can be backed by arena chunks. Implies `std`. |
//! | `hashbrown` | Lets [`Arena`] back [`hashbrown`](https://crates.io/crates/hashbrown) collections via [`Arena::alloc_hash_map`], [`Arena::alloc_hash_map_with_capacity`], [`Arena::alloc_set`], and [`Arena::alloc_set_with_capacity`]. |

#![no_std]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/multitude/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/multitude/favicon.ico")]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

#[doc(hidden)]
pub mod __private;
mod alloc_handle;
mod allocator_impl;
mod arc;
mod arena;
mod arena_builder;
#[cfg(any(test, feature = "stats"))]
mod arena_stats;
mod r#box;
mod coerce;
mod cow;
#[cfg(any(test, feature = "serde"))]
#[cfg_attr(docsrs, doc(cfg(feature = "serde")))]
pub mod de;
#[cfg(any(test, feature = "dst"))]
#[cfg_attr(docsrs, doc(cfg(feature = "dst")))]
pub mod dst;
mod error;
mod from_in;
mod internal;
mod local_allocator_impl;
mod local_arena;
mod local_arena_builder;
mod local_box;
mod local_cow;
mod local_rc;
mod rc;
pub mod strings;
mod sync_fence;
mod thin_smart_ptr_common;
pub mod vec;

#[cfg(test)]
mod tests_support;

// Integrations that expose named types are public; integrations that only
// add impls and inherent methods remain private.
#[cfg(any(test, feature = "bytemuck"))]
#[cfg_attr(docsrs, doc(cfg(feature = "bytemuck")))]
pub mod bytemuck;
#[cfg(any(test, feature = "bytes"))]
#[cfg_attr(docsrs, doc(cfg(feature = "bytes")))]
mod bytes;
#[cfg(any(test, feature = "bytesbuf"))]
#[cfg_attr(docsrs, doc(cfg(feature = "bytesbuf")))]
mod bytesbuf;
#[cfg(any(test, feature = "bytemuck"))]
mod local_bytemuck;
#[cfg(any(test, feature = "zerocopy"))]
mod local_zerocopy;
#[cfg(any(test, feature = "zerocopy"))]
#[cfg_attr(docsrs, doc(cfg(feature = "zerocopy")))]
pub mod zerocopy;

pub use self::alloc_handle::Alloc;
pub use self::arc::Arc;
pub use self::arena::Arena;
pub use self::arena_builder::ArenaBuilder;
#[cfg(any(test, feature = "stats"))]
#[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
pub use self::arena_stats::ArenaStats;
pub use self::r#box::Box;
pub use self::coerce::Coercion;
pub use self::cow::Cow;
pub use self::error::AllocError;
pub use self::from_in::{FromIn, IntoIn, LocalFromIn, LocalIntoIn};
#[doc(hidden)]
pub use self::internal::thin_dst::{HandleMetadata, MetadataPolicy, SmartPointerPointee};
pub use self::local_arena::LocalArena;
pub use self::local_arena_builder::LocalArenaBuilder;
pub use self::local_box::LocalBox;
pub use self::local_cow::LocalCow;
pub use self::local_rc::LocalRc;
pub use self::rc::Rc;
