// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Debug;

use bytesbuf::BytesView;

/// Allows asynchronous writing of immutable [`BytesView`] byte sequences.
///
/// For dynamic dispatch (`dyn Write` / `dyn Read + Write`), see [`DynWrite`](crate::dynamic::DynWrite),
/// [`DynWriter`](crate::dynamic::DynWriter), and [`DynStream`](crate::dynamic::DynStream).
#[trait_variant::make(Send)]
pub trait Write: Debug {
    /// Type used to signal errors by the implementation of this trait.
    type Error: std::error::Error + Send + Sync + 'static;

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
    /// sink.write(BytesView::from_static(b"Hello, world!")).await.unwrap();
    /// # }));
    /// # }
    /// # }
    /// ```
    async fn write(&mut self, data: BytesView) -> Result<(), Self::Error>;
}
