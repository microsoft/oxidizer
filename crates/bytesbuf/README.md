<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/logo.png" alt="Bytesbuf Logo" width="96">

# Bytesbuf

[![crate.io](https://img.shields.io/crates/v/bytesbuf.svg)](https://crates.io/crates/bytesbuf)
[![docs.rs](https://docs.rs/bytesbuf/badge.svg)](https://docs.rs/bytesbuf)
[![MSRV](https://img.shields.io/crates/msrv/bytesbuf)](https://crates.io/crates/bytesbuf)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Types for creating and manipulating byte sequences.

## Crate features

* The **`std` Cargo feature** *(enabled by default)* enables the global memory pool, standard I/O
  adapters, and metrics. Disable it for `#![no_std]` environments; the crate still requires
  `alloc` and pointer-width atomics.
* **`bytes-compat`** enables interoperability with the `bytes` crate and is available with or
  without `std`.
* **`seismograph`** enables lazy logical buffer identities for I/O recording and implies `std`.
* **`test-util`** enables memory providers intended for tests and implies `std`.

<img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/bytesbuf/docs/diagrams/Introduction.png" alt="Diagram showing byte sequences inside BytesView and BytesBuf" />

Types in this crate enable you to operate on logical sequences of bytes stored in memory,
similar to a `&[u8]` but with some key differences:

* The bytes in a byte sequence are not required to be consecutive in memory.
* The bytes in a byte sequence are always immutable (append-only construction).

In practical terms, you may think of a byte sequence as a `Vec<Vec<u8>>` whose contents are
treated as one logical sequence of bytes. Byte sequences are created via [`BytesBuf`][__link0] and
consumed via [`BytesView`][__link1].

The primary motivation for using byte sequences instead of simple byte slices is to enable
high-performance zero-copy I/O APIs to produce and consume byte sequences with minimal overhead.

## Consuming Byte Sequences

A byte sequence is typically consumed by reading its contents from the start. This is done via the
[`BytesView`][__link2] type, which is a view over a byte sequence. When reading data, the bytes read are
removed from the front of the view, shrinking it to only the remaining bytes.

There are many helper methods on this type for easily consuming bytes from the view:

* [`get_u64_le()`][__link3] and the sibling `get_<type>_<endianness>()` methods read numbers of a
  specific primitive type (`u16`/`i16` through `u128`/`i128`, plus `f32`/`f64`) in little-,
  big-, or native-endian byte order.
* [`get_byte()`][__link4] reads a single byte.
* [`copy_to_slice()`][__link5] copies bytes into a provided slice.
* [`copy_to_uninit_slice()`][__link6] copies bytes into a provided uninitialized slice.
* With the `std` feature, [`BytesView`][__link7] implements [`std::io::Read`][__link8] and [`std::io::BufRead`][__link9]
  directly, since
  it is already a buffered byte sequence.

```rust
use bytesbuf::BytesView;

fn consume_message(mut message: BytesView) {
    // We read the message and calculate the sum of all the words in it.
    let mut sum: u64 = 0;

    while !message.is_empty() {
        let word = message.get_u64_le();
        sum = sum.saturating_add(word);
    }

    println!("Message received. The sum of all words in the message is {sum}.");
}
```

If the helper methods are not sufficient, you can access the byte sequence behind the [`BytesView`][__link10]
via byte slices using the following fundamental methods that underpin the convenience methods:

* [`first_slice()`][__link11] returns the first slice of bytes that makes up the byte sequence. The
  length of this slice is determined by the memory layout of the byte sequence and the first slice
  may not contain all the bytes.
* [`advance()`][__link12] marks bytes from the beginning of [`first_slice()`][__link13] as read, shrinking the
  view by the corresponding amount and moving remaining data up to the front.
  When you advance past the slice returned by [`first_slice()`][__link14], the next call to [`first_slice()`][__link15]
  will return a new slice of bytes starting from the new front position of the view.

```rust
use bytesbuf::BytesView;

let len = bytes.len();
let mut slice_lengths = Vec::new();

while !bytes.is_empty() {
    let slice = bytes.first_slice();
    slice_lengths.push(slice.len());

    // We have completed processing this slice. All we wanted was to know its length.
    // We can now mark this slice as consumed, revealing the next slice for inspection.
    bytes.advance(slice.len());
}

println!("Inspected a view over {len} bytes with slice lengths: {slice_lengths:?}");
```

To reuse a [`BytesView`][__link16], clone it before consuming the contents. This is a cheap
zero-copy operation.

```rust
use bytesbuf::BytesView;

assert_eq!(bytes.len(), 16);

let mut bytes_clone = bytes.clone();
assert_eq!(bytes_clone.len(), 16);

// Consume 8 bytes from the front.
_ = bytes_clone.get_u64_le();
assert_eq!(bytes_clone.len(), 8);

// Operations on the clone have no effect on the original view.
assert_eq!(bytes.len(), 16);
```

## Producing Byte Sequences

For creating a byte sequence, you first need some memory capacity to put the bytes into. This
means you need a memory provider, which is a type that implements the [`Memory`][__link17] trait.

Obtaining a memory provider is generally straightforward. Simply use the first matching option
from the following list:

1. If you are creating byte sequences for the purpose of submitting them to a specific
   object of a known type (e.g. writing them to a `TcpConnection`), the target type will
   typically implement the [`HasMemory`][__link18] trait, which gives you a suitable memory
   provider instance via [`HasMemory::memory()`][__link19]. Use this as the memory provider - this
   object will give you memory capacity with a configuration that is optimal for
   delivering bytes of data to that specific consumer (e.g. `TcpConnection`).
1. If you are creating byte sequences as part of usage-neutral data processing, receive a
   provider from the application. With the `std` feature, the application can create one
   shared [`GlobalPool`][__link20]. Pass the pool through library builders instead of constructing a
   provider inside library code. In a `no_std` environment, the application provides its own
   specialized implementation of [`Memory`][__link21].

The application is the composition root of the executable binary. It is responsible for
selecting the provider lifetime and policy. For example, its `main` function can create a
`GlobalPool` and pass clones to every downstream component. A library’s constructor or builder
should receive this dependency. Use [`OpaqueMemory`][__link22] when the public builder does not need to
expose a generic provider type.

For a test or benchmark binary, create one static lazy `GlobalPool` for general-purpose
memory needs. Pass that pool to the code under test. Tests that require a specific memory
provider or test `GlobalPool` behavior can create a provider for that scenario instead.

Once you have a memory provider, you can reserve memory from it by calling
[`Memory::reserve()`][__link23] on it. This returns a [`BytesBuf`][__link24] with at least the requested
number of bytes of memory capacity.

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut buf = memory.reserve(100);
```

Now that you have the memory capacity in a [`BytesBuf`][__link25], you can fill the memory
capacity with bytes of data. Creating byte sequences in a [`BytesBuf`][__link26] is an
append-only process - you can only add data to the end of the buffered sequence.

There are many helper methods on [`BytesBuf`][__link27] for easily appending bytes to the buffer:

* [`put_u64_le()`][__link28] and the sibling `put_<type>_<endianness>()` methods append numbers of a
  specific primitive type (`u16`/`i16` through `u128`/`i128`, plus `f32`/`f64`) in little-,
  big-, or native-endian byte order.
* [`put_slice()`][__link29] appends a slice of bytes.
* [`put_byte()`][__link30] appends a single byte.
* [`put_byte_repeated()`][__link31] appends multiple repetitions of a byte.
* [`put_bytes()`][__link32] appends an existing [`BytesView`][__link33].

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut buf = memory.reserve(100);

buf.put_u64_be(1234);
buf.put_u64_be(5678);
buf.put_slice(*b"Hello, world!");
```

If the helper methods are not sufficient, you can write contents directly into mutable byte slices
using the fundamental methods that underpin the convenience methods:

* [`first_unfilled_slice()`][__link34] returns a mutable slice of uninitialized bytes from the beginning of the
  buffer’s remaining capacity. The length of this slice is determined by the memory layout
  of the buffer and it may not contain all the capacity that has been reserved.
* [`advance()`][__link35] declares that a number of bytes at the beginning of [`first_unfilled_slice()`][__link36]
  have been initialized with data and are no longer unused. This will mark these bytes as valid for
  consumption and advance [`first_unfilled_slice()`][__link37] to the next slice of unused memory capacity
  if the current slice has been completely filled.

See `examples/bb_slice_by_slice_write.rs` for an example of how to use these methods.

If you do not know exactly how much memory you need in advance, you can extend the [`BytesBuf`][__link38]
capacity on demand by calling [`BytesBuf::reserve`][__link39]. You can use [`remaining_capacity()`][__link40]
to identify how much unused memory capacity is available.

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut buf = memory.reserve(100);

// .. write some data into the buffer ..

// We discover that we need 80 additional bytes of memory! No problem.
buf.reserve(80, &memory);

// Remember that a memory provider can always provide more memory than requested.
assert!(buf.capacity() >= 100 + 80);
assert!(buf.remaining_capacity() >= 80);
```

When you have written your byte sequence into the memory capacity of the [`BytesBuf`][__link41], you can consume
the data in the buffer as a [`BytesView`][__link42].

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut buf = memory.reserve(100);

buf.put_u64_be(1234);
buf.put_u64_be(5678);
buf.put_slice(*b"Hello, world!");

let message = buf.consume_all();
```

This can be done piece by piece, and you can continue writing to the [`BytesBuf`][__link43]
after consuming some already written bytes.

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut buf = memory.reserve(100);

buf.put_u64_be(1234);
buf.put_u64_be(5678);

let first_8_bytes = buf.consume(8);
let second_8_bytes = buf.consume(8);

buf.put_slice(*b"Hello, world!");

let final_contents = buf.consume_all();
```

If you already have a [`BytesView`][__link44] that you want to write into a [`BytesBuf`][__link45], call
[`BytesBuf::put_bytes`][__link46]. This is a highly efficient zero-copy operation
that reuses the memory capacity of the view you are appending.

```rust
use bytesbuf::mem::Memory;

let memory = connection.memory();

let mut header_builder = memory.reserve(16);
header_builder.put_u64_be(1234);
let header = header_builder.consume_all();

let mut buf = memory.reserve(128);
buf.put_bytes(header);
buf.put_slice(*b"Hello, world!");
```

Note that there is no requirement that the memory capacity of the buffer and the
memory capacity of the view being appended come from the same memory provider. It is valid
to mix and match memory from different providers, though this may disable some optimizations.

## Implementing Types that Produce or Consume Byte Sequences

If you are implementing a type that produces or consumes byte sequences, you should
implement the [`HasMemory`][__link47] trait to make it possible for the caller to use optimally
configured memory when creating the byte sequences or buffers to use with your type.

Even if the implementation of your type today is not capable of taking advantage of
optimizations that depend on the memory configuration, it may be capable of doing so
in the future or may, today or in the future, pass the data to another type that
implements [`HasMemory`][__link48], which can take advantage of memory optimizations.
Therefore, it is best to implement this trait on all types that consume byte sequences
via [`BytesView`][__link49] or produce byte sequences via [`BytesBuf`][__link50].

The recommended implementation strategy for [`HasMemory`][__link51] is as follows:

* If your type always passes a [`BytesView`][__link52] or [`BytesBuf`][__link53] to another type that
  implements [`HasMemory`][__link54], simply forward the memory provider from the other type.
* If your type can take advantage of optimizations enabled by specific memory configurations,
  (e.g. because it uses operating system APIs that unlock better performance when the memory
  is appropriately configured), return a memory provider that performs the necessary
  configuration.
* If your type neither passes anything to another type that implements [`HasMemory`][__link55]
  nor can take advantage of optimizations enabled by specific memory configurations, store a
  provider received from the application and return it as the memory provider. Prefer
  [`OpaqueMemory`][__link56] at a builder boundary when callers may supply different provider types.

Example of forwarding the memory provider (see `examples/bb_has_memory_forwarding.rs`
for full code):

```rust
use bytesbuf::mem::{HasMemory, MemoryShared};

impl HasMemory for ConnectionZeroCounter {
    fn memory(&self) -> impl MemoryShared {
        self.connection.memory()
    }
}
```

Example of returning a memory provider that performs configuration for optimal memory (see
`examples/bb_has_memory_optimizing.rs` for full code):

```rust
use bytesbuf::mem::{CallbackMemory, HasMemory, MemoryShared};

/// Represents the optimal memory configuration for a UDP connection when reserving I/O memory.
const UDP_CONNECTION_OPTIMAL_MEMORY_CONFIGURATION: MemoryConfiguration = MemoryConfiguration {
    requires_page_alignment: false,
    zero_memory_on_release: false,
    requires_registered_memory: true,
};

impl HasMemory for UdpConnection {
    fn memory(&self) -> impl MemoryShared {
        // The I/O memory provider carries the thread-affine state, which is relocated when the
        // returned provider is moved between threads via a thread-aware runtime mechanism.
        let io_memory = self.io_context.io_memory();

        CallbackMemory::new(io_memory, |io_memory, min_len| {
            io_memory.reserve_with_config(min_len, &UDP_CONNECTION_OPTIMAL_MEMORY_CONFIGURATION)
        })
    }
}

```

Example of returning an application-owned provider when the type is agnostic toward memory
configuration
(see `examples/bb_has_memory_global.rs` for full code):

```rust
use bytesbuf::mem::{HasMemory, MemoryShared, OpaqueMemory};

impl HasMemory for ChecksumCalculator {
    fn memory(&self) -> impl MemoryShared {
        // Cloning a memory provider is intended to be a cheap operation, reusing resources.
        self.memory.clone()
    }
}
```

It is generally expected that all types work with byte sequences using memory from any provider.
It is true that in some cases this may be impossible (e.g. because you are interacting directly
with a device driver that requires the data to be in a specific physical memory module) but
these cases will be rare and must be explicitly documented.

If your type can take advantage of optimizations enabled by specific memory configurations,
it needs to determine whether a byte sequence actually uses the desired memory configuration.
This can be done by inspecting the provided byte sequence and the memory metadata it exposes.
If the metadata indicates a suitable configuration, the optimal implementation can be used.
Otherwise, the implementation can fall back to a generic implementation that works with any
byte sequence.

Example of identifying whether a byte sequence uses the optimal memory configuration (see
`examples/bb_optimal_path.rs` for full code):

```rust
use bytesbuf::BytesView;

pub fn write(&mut self, message: BytesView) {
    // We now need to identify whether the message actually uses memory that allows us to
    // use the optimal I/O path. There is no requirement that the data passed to us contains
    // only memory with our preferred configuration.

    let use_optimal_path = message.slices().all(|(_, meta)| {
        // If there is no metadata, the memory is not I/O memory.
        meta.is_some_and(|meta| {
            // If the type of metadata does not match the metadata
            // exposed by the I/O memory provider, the memory is not I/O memory.
            let Some(io_memory_configuration) = meta.downcast_ref::<MemoryConfiguration>()
            else {
                return false;
            };

            // If the memory is I/O memory but is not not pre-registered
            // with the operating system, we cannot use the optimal path.
            io_memory_configuration.requires_registered_memory
        })
    });

    if use_optimal_path {
        self.write_optimal(message);
    } else {
        self.write_fallback(message);
    }
}
```

Note that there is no requirement that a byte sequence consists of homogeneous memory. Different
parts of the byte sequence may come from different memory providers, so all chunks must be
checked for compatibility.

## Compatibility with the `bytes` Crate

The popular [`Bytes`][__link57] type from the `bytes` crate is often used in the Rust ecosystem to
represent simple byte buffers of consecutive bytes. For compatibility with this commonly used
type, this crate offers conversion methods to translate between [`BytesView`][__link58] and [`Bytes`][__link59]
when the `bytes-compat` Cargo feature is enabled:

* `BytesView::to_bytes()` converts a [`BytesView`][__link60] into a [`Bytes`][__link61] instance. This
  is not always zero-copy because a byte sequence is not guaranteed to be consecutive in memory.
  You are discouraged from using this method in any performance-relevant logic path.
* `BytesView::from(Bytes)` or `let s: BytesView = bytes.into()` converts a [`Bytes`][__link62] instance
  into a [`BytesView`][__link63]. This is an efficient zero-copy operation that reuses the memory of the
  `Bytes` instance.

## Static Data

You may have static data in your logic, such as the names/prefixes of request/response headers:

```rust
const HEADER_PREFIX: &[u8] = b"Unix-Milliseconds: ";
```

Optimal processing of static data requires satisfying multiple requirements:

* We want zero-copy processing when consuming this data.
* We want to use memory that is optimally configured for the context in which the data is
  consumed (e.g. network connection, file, etc).

The standard pattern here is to use [`OnceLock`][__link64] to lazily initialize a [`BytesView`][__link65] from
the static data on first use. Obtain this provider from the consuming object, which received
it from the application, rather than creating a provider in the library.

```rust
use std::sync::OnceLock;

use bytesbuf::BytesView;

const HEADER_PREFIX: &[u8] = b"Unix-Milliseconds: ";

// We transform the static data into a BytesView on first use, via OnceLock.
//
// You are expected to reuse this variable as long as the context does not change.
// For example, it is typically fine to share this across multiple network connections
// because they all likely use the same memory configuration. However, writing to files
// may require a different memory configuration for optimality, so you would need a different
// `BytesView` for that. Such details will typically be documented in the API documentation
// of the type that consumes the `BytesView` (e.g. a network connection or a file writer).
let header_prefix = OnceLock::<BytesView>::new();

for _ in 0..10 {
    let mut connection = Connection::accept();

    // The static data is transformed into a BytesView on first use, using memory optimally configured
    // for network connections. The underlying principle is that memory optimally configured for one network
    // connection is likely also optimally configured for another network connection, enabling efficient reuse.
    let header_prefix = header_prefix
        .get_or_init(|| BytesView::copied_from_slice(HEADER_PREFIX, &connection.memory()));

    // Now we can use the `header_prefix` BytesView in the connection logic.
    // Cloning a BytesView is a cheap zero-copy operation.
    connection.write(header_prefix.clone());
}
```

Different usages (e.g. file vs network) may require differently configured memory for optimal
performance, so you may need a different `BytesView` if the same static data is to be used
in different contexts.

## Testing

For general-purpose test or benchmark memory, create one lazily initialized static
[`GlobalPool`][__link66] in the test or benchmark binary. This models the application-owned provider and
avoids allocating a separate pool for each test. Pass this provider to the code under test.

```rust
use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
```

This crate also exposes special-purpose memory providers that are not optimized for real-world
usage but may be useful to test corner cases of byte sequence processing in your code.

See the `mem::testing` module for details (requires `test-util` Cargo feature).


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/bytesbuf">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbxNFnSaMx7SUbxa8YrPh5hXcbAOSCuL9Qs3kb3zVXh5ynji5hZIGCaGJ5dGVzYnVmZjAuMTUuMA
 [__link0]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link1]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link10]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link11]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::first_slice
 [__link12]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::advance
 [__link13]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::first_slice
 [__link14]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::first_slice
 [__link15]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::first_slice
 [__link16]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link17]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::Memory
 [__link18]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link19]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory::memory
 [__link2]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link20]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::GlobalPool
 [__link21]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::Memory
 [__link22]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::OpaqueMemory
 [__link23]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::Memory::reserve
 [__link24]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link25]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link26]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link27]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link28]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_u64_le
 [__link29]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_slice
 [__link3]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::get_u64_le
 [__link30]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_byte
 [__link31]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_byte_repeated
 [__link32]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_bytes
 [__link33]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link34]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::first_unfilled_slice
 [__link35]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::advance
 [__link36]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::first_unfilled_slice
 [__link37]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::first_unfilled_slice
 [__link38]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link39]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::reserve
 [__link4]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::get_byte
 [__link40]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::remaining_capacity
 [__link41]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link42]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link43]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link44]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link45]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link46]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf::put_bytes
 [__link47]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link48]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link49]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link5]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::copy_to_slice
 [__link50]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link51]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link52]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link53]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesBuf
 [__link54]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link55]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::HasMemory
 [__link56]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::OpaqueMemory
 [__link57]: https://docs.rs/bytes/latest/bytes/struct.Bytes.html
 [__link58]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link59]: https://docs.rs/bytes/latest/bytes/struct.Bytes.html
 [__link6]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView::copy_to_uninit_slice
 [__link60]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link61]: https://docs.rs/bytes/latest/bytes/struct.Bytes.html
 [__link62]: https://docs.rs/bytes/latest/bytes/struct.Bytes.html
 [__link63]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link64]: https://doc.rust-lang.org/stable/std/?search=sync::OnceLock
 [__link65]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link66]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=mem::GlobalPool
 [__link7]: https://docs.rs/bytesbuf/0.15.0/bytesbuf/?search=BytesView
 [__link8]: https://doc.rust-lang.org/stable/std/?search=io::Read
 [__link9]: https://doc.rust-lang.org/stable/std/?search=io::BufRead
