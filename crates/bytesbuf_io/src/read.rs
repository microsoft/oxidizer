// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;

use bytesbuf::BytesBuf;

/// Asynchronously reads byte sequences into [`BytesBuf`]s.
///
/// # Choosing a read method
///
/// * **[`read`](Self::read) *(preferred default)*** — let the reader choose the chunk size
///   and buffer memory (such as a pooled or pre-registered receive buffer). Use this for
///   streaming reads, forwarding data, or whenever you do not need a specific destination
///   buffer or exact byte cap.
/// * **[`read_into`](Self::read_into)** — append more bytes into a [`BytesBuf`] you already
///   hold (for example, accumulating an incomplete protocol frame or targeting a custom
///   [`Allocator`]).
/// * **[`read_at_most_into`](Self::read_at_most_into)** — same as `read_into`, with an upper
///   bound on how many bytes may be read in one call (useful for fixed-size headers, budgets,
///   or bounded framing). To loop until an exact count arrives, use
///   [`ReadExt::read_exactly`](crate::ext::ReadExt::read_exactly).
///
/// # Ownership
///
/// All methods take `&mut self`, ensuring at most one read operation is active on a given
/// reader handle at a time.
///
/// For dynamic dispatch (`dyn Read` / `dyn Read + Write`), see [`DynRead`](crate::dynamic::DynRead),
/// [`DynReader`](crate::dynamic::DynReader), and [`DynStream`](crate::dynamic::DynStream).
#[trait_variant::make(Send)]
pub trait Read {
    /// Type used to signal errors by the implementation of this trait.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Reads the next available chunk into a reader-chosen buffer.
    ///
    /// Preferred default for general reading: lets the implementation pick the chunk size
    /// and optimal backing memory (for example, a pooled receive buffer). Returns an empty
    /// [`BytesBuf`] on end of stream.
    async fn read(&mut self) -> Result<BytesBuf, Self::Error>;

    /// Reads the next available chunk into `into`.
    ///
    /// Use when appending to an existing buffer (such as an incomplete frame) or reading into
    /// a buffer with a custom [`Allocator`]. Returns `(bytes_read, buf)` with `0` indicating
    /// end of stream.
    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Self::Error>;

    /// Reads at most `len` bytes into `into`.
    ///
    /// Use when you need a strict upper bound on bytes read (for example, bounded framing or
    /// fixed-size headers). Returns `(bytes_read, buf)` with `0` indicating end of stream.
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
}
