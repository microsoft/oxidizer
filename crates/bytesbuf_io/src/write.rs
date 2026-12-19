// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use bytesbuf::BytesView;
use bytesbuf::alloc::BufferAllocator;

/// Asynchronously writes immutable [`BytesView`] sequences.
///
/// [`write`](Self::write) always writes the entire view or returns an error; callers do not
/// need a manual partial-write loop. Passing a [`BytesView`] obtained from a reader or pooled
/// buffer allows transports to send data without copying.
///
/// For dynamic dispatch (`dyn Write` / `dyn Read + Write`), see [`DynWrite`](crate::dynamic::DynWrite),
/// [`DynWriter`](crate::dynamic::DynWriter), and [`DynStream`](crate::dynamic::DynStream).
#[trait_variant::make(Send)]
pub trait Write {
    /// Type used to signal errors by the implementation of this trait.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Returns the preferred allocator for buffers written to this sink.
    ///
    /// Defaults to [`BufferAllocator::global()`]. Kernel-registered transports (such as
    /// Winsock RIO or Linux `io_uring`) override this to return a slab-backed
    /// [`BufferAllocator`] carrying their slot size as
    /// [`preferred_block_size`](BufferAllocator::preferred_block_size), enabling zero-copy
    /// writes without backend-specific caller logic.
    #[must_use]
    fn tx_allocator(&self) -> BufferAllocator {
        BufferAllocator::global()
    }

    /// Writes the entire provided byte sequence.
    ///
    /// Partial writes are treated as an error.
    ///
    /// # Example
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "test-util")] {
    /// # testing_aids::execute_or_terminate_process(|| futures::executor::block_on(async {
    /// use bytesbuf::BytesView;
    /// use bytesbuf_io::Write;
    /// use bytesbuf_io::testing::Null;
    ///
    /// let mut sink = Null::new();
    /// sink.write(BytesView::from_static(b"Hello, world!"))
    ///     .await
    ///     .unwrap();
    /// # }));
    /// # }
    /// # }
    /// ```
    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error>;
}
