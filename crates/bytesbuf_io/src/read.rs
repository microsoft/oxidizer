// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
use std::fmt::Debug;

use bytesbuf::BytesBuf;

/// Asynchronously reads byte sequences into [`BytesBuf`]s.
///
/// # Ownership
///
/// All methods take `&mut self`, ensuring at most one read operation is active on a given
/// reader handle at a time.
///
/// # Allocator flexibility
///
/// [`read_at_most_into`](Self::read_at_most_into) and [`read_more_into`](Self::read_more_into)
/// accept a [`BytesBuf<A>`] parameterized by any [`Allocator`]. Implementations with specialized
/// memory pools (such as registered RIO or `io_uring` slabs) can still extend an empty
/// `BytesBuf<Global>` from their own slab pool via [`BytesBuf::reserve_in`].
///
/// For dynamic dispatch (`dyn Read` / `dyn Read + Write`), see [`DynRead`](crate::dynamic::DynRead),
/// [`DynReader`](crate::dynamic::DynReader), and [`DynStream`](crate::dynamic::DynStream).
#[trait_variant::make(Send)]
pub trait Read: Debug {
    /// Type used to signal errors by the implementation of this trait.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Reads at most `len` bytes into the provided buffer.
    ///
    /// Returns `(bytes_read, buf)` with `0` indicating end of stream.
    ///
    /// # Example
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # testing_aids::execute_or_terminate_process(|| futures::executor::block_on(async {
    /// use bytesbuf::BytesBuf;
    /// use bytesbuf_io::Read;
    /// use bytesbuf_io::testing::Null;
    ///
    /// let mut source = Null::new();
    /// let buf = BytesBuf::with_capacity(100);
    /// let (bytes_read, mut buf) = source.read_at_most_into(10, buf).await.unwrap();
    /// assert!(bytes_read <= 10);
    /// let _bytes = buf.consume_all();
    /// # }));
    /// # }
    /// # }
    /// ```
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error>;

    /// Reads an arbitrary number of bytes into `into`.
    ///
    /// Reads an implementation-chosen number of bytes into the provided buffer,
    /// returning `(bytes_read, buf)` with `0` indicating end of stream.
    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Self::Error>;

    /// Reads an arbitrary number of bytes into a new [`BytesBuf`].
    ///
    /// Reads an implementation-chosen number of bytes, returning an empty buffer on end of stream.
    async fn read_any(&mut self) -> Result<BytesBuf, Self::Error>;
}
