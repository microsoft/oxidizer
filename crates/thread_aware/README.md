<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/thread_aware/logo.png" alt="Thread Aware Logo" width="96">

# Thread Aware

[![crate.io](https://img.shields.io/crates/v/thread_aware.svg)](https://crates.io/crates/thread_aware)
[![docs.rs](https://docs.rs/thread_aware/badge.svg)](https://docs.rs/thread_aware)
[![MSRV](https://img.shields.io/crates/msrv/thread_aware)](https://crates.io/crates/thread_aware)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Essential building blocks for thread-per-core libraries.

## Crate features

* The **`std` Cargo feature** *(enabled by default)* enables the `ThreadBuilder` runtime
  integration API.
* **`derive`** *(default)* re-exports the `#[derive(ThreadAware)]` macro.
* Disable default features for `#![no_std]` environments. The core thread vocabulary,
  closures, and wrappers remain available.
  Enable `derive` explicitly if the derive macro is needed.

`no_std` environments require `alloc` and pointer-width atomics.

This crate re-exports every type from [`thread_aware_core`][__link0], which is the authoritative stable
relocation contract. It adds derive support, closures, wrappers, runtime thread construction,
and runtime thread construction.

## Theory of Operation

At a high level, this crate enables thread migrations of state via the [`ThreadAware`][__link1] trait:

* Runtimes (and similar) can use it to inform types that they were just moved across a thread or NUMA boundary.
* The authors of said types can then act on this information to implement performance optimizations. Such optimizations
  might include re-allocating memory in a new NUMA region, connecting to a thread-local I/O scheduler,
  or detaching from shared, possibly contended memory with the previous thread.

Similar to [`Clone`][__link2], there are no exact semantic prescriptions of how types should behave on relocation.
They might continue to share some state (e.g., a common cache) or fully detach from it for performance reasons.
The primary goal is performance, so types should aim to minimize contention on synchronization primitives
and cross-NUMA memory access. Like `Clone`, the relocation itself should be mostly transparent and predictable
to users.
Relocation is always a callback on the current thread: the runtime must move or schedule the value
to the destination first, then invoke [`ThreadAware::relocate`][__link3] on that destination thread.
The destination argument describes the thread executing the callback; it does not identify a
remote thread for the callback to run on. This is important for implementations that release,
allocate, or initialize thread- and NUMA-local state.

### Implementing [`ThreadAware`][__link4]

In most cases [`ThreadAware`][__link5] should be implemented via the provided derive macro.
As thread-awareness of a type usually involves letting all contained fields know of an ongoing
relocation, the derive macro does just that. A default impl is provided for many `std` types,
so the macro should ‘just work’ on most compounds of built-ins.

### Relation to [`Send`][__link6]

[`ThreadAware`][__link7] requires [`Send`][__link8] as a supertrait. Types are first sent to the destination
thread, then the [`ThreadAware`][__link9] relocation notification is invoked on that same thread.

### Thread vs. Core Semantics

As this library is primarily intended for use in thread-per-core runtimes,
we use the terms ‘thread’ and ‘core’ interchangeably. The assumption is that items
primarily arrive on different threads, where each thread is pinned to a different CPU core.
Should a runtime utilize more than one thread per core (e.g., for internal I/O) user code should
be able to observe this fact.

### [`ThreadAware`][__link10] vs. [`Unaware`][__link11]

Sometimes you might need to move inert types as-is, essentially bypassing all
thread-aware handling. These might be foreign types that carry no allocation, do
no I/O, or otherwise do not require any thread-specific handling.

[`Unaware`][__link12] can be used to encapsulate such types, a wrapper that itself implements [`ThreadAware`][__link13], but
otherwise does not react to it. You can think of it as a `MoveAsIs<T>`. However, it was
deliberately named `Unaware` to signal that only types which are genuinely unaware of their
thread relocations (i.e., don’t impl [`ThreadAware`][__link14]) should be wrapped in such.

Wrapping types that implement the trait is discouraged, as it will prevent them from properly
relocating and might have an impact on their performance, but not correctness, see below.

### Performance vs. Correctness

It is important to note that [`ThreadAware`][__link15] is a cooperative performance optimization and contention avoidance
primitive, not a guarantee of behavior for either the caller or callee. In other words, callers and runtimes must
continue to operate correctly if the trait is invoked incorrectly.

In particular, [`ThreadAware`][__link16] may not always be invoked when a type leaves the current thread.
While runtimes should reduce the incidence of that through their API design, it may nonetheless
happen via [`std::thread::spawn`][__link17] and other means. In these cases types should still function
correctly, although they might experience degraded performance through contention of now-shared
resources.

### Provided Implementations

[`thread_aware_core`][__link18] implements [`ThreadAware`][__link19] for core, alloc, and standard library types.
Implementations for third-party types live with those types once the stable trait can be adopted
natively. Until then, inert foreign values can be wrapped in [`Unaware`][__link20].

## Features

* The **`std` Cargo feature** *(enabled by default)* enables the `ThreadBuilder` runtime
  integration API. Disable it for `#![no_std]` environments; the crate then requires `alloc`
  and pointer-width atomics.
* **`derive`** *(default)*: Re-exports the `#[derive(ThreadAware)]` macro from the companion
  `thread_aware_macros` crate. Disable to avoid pulling in proc-macro code in minimal
  environments. For derive support without `std`, use
  `default-features = false, features = ["derive"]`.

## Examples

### Using the [`ThreadAware` derive macro][__link21]

When the `derive` feature (enabled by default) is active you can simply
use the [`ThreadAware` derive macro][__link22] instead of writing the
implementation manually.

```rust
use thread_aware::ThreadAware;

#[derive(Debug, Clone, ThreadAware)]
struct Scratch;

#[derive(Debug, Clone, ThreadAware)]
struct Dictionary;

// The derive forwards relocation to both fields so they can adapt to the
// destination worker's memory.
#[derive(Debug, Clone, ThreadAware)]
struct Encoder {
    scratch: Scratch,
    dictionary: Dictionary,
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/thread_aware">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQb2BSZF1LtetwbabNziVeo7FUb4HntBI8toIobIOHs_7jkN6BhZIOCbHRocmVhZF9hd2FyZWYwLjEyLjWCcXRocmVhZF9hd2FyZV9jb3JlZTAuMS42gnN0aHJlYWRfYXdhcmVfbWFjcm9zZjAuMTIuNQ
 [__link0]: https://docs.rs/thread_aware_core
 [__link1]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link10]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link11]: https://docs.rs/thread_aware/0.12.5/thread_aware/?search=Unaware
 [__link12]: https://docs.rs/thread_aware/0.12.5/thread_aware/?search=Unaware
 [__link13]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link14]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link15]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link16]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link17]: https://doc.rust-lang.org/stable/std/?search=thread::spawn
 [__link18]: https://docs.rs/thread_aware_core
 [__link19]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link2]: https://doc.rust-lang.org/stable/std/clone/trait.Clone.html
 [__link20]: https://docs.rs/thread_aware/0.12.5/thread_aware/?search=Unaware
 [__link21]: https://docs.rs/thread_aware_macros/0.12.5/thread_aware_macros/?search=ThreadAware
 [__link22]: https://docs.rs/thread_aware_macros/0.12.5/thread_aware_macros/?search=ThreadAware
 [__link3]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware::relocate
 [__link4]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link5]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link6]: https://doc.rust-lang.org/stable/std/marker/trait.Send.html
 [__link7]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
 [__link8]: https://doc.rust-lang.org/stable/std/marker/trait.Send.html
 [__link9]: https://docs.rs/thread_aware_core/0.1.6/thread_aware_core/?search=ThreadAware
