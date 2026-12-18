// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(any(test, feature = "futures-stream"))]
use std::pin::Pin;

use bytesbuf::{BytesBuf, BytesView};

use crate::Read;
#[cfg(any(test, feature = "futures-stream"))]
use crate::futures::ReadAsFuturesStream;

/// Universal convenience methods built on top of [`Read`].
///
/// Implemented for all types that implement [`Read`].
#[trait_variant::make(Send)]
pub trait ReadExt: Read {
    /// Reads exactly `len` bytes into a new buffer.
    async fn read_exactly(&mut self, len: usize) -> Result<BytesView, crate::Error>;

    /// Transforms the `Read` into a `futures::Stream`.
    #[cfg(any(test, feature = "futures-stream"))]
    fn into_futures_stream(self) -> Pin<Box<ReadAsFuturesStream<Self>>>
    where
        Self: Sized;
}

impl<T> ReadExt for T
where
    T: Read + ?Sized,
{
    async fn read_exactly(&mut self, len: usize) -> Result<BytesView, crate::Error> {
        // Start with an empty buffer so completion backends (e.g. RIO, io_uring) can grow it
        // directly from their registered slab pool via `reserve_in`.
        let mut buffer = BytesBuf::new();

        while buffer.len() < len {
            let remaining = len.checked_sub(buffer.len()).expect("guarded by loop condition");

            let (bytes_read, new_buffer) = self.read_at_most_into(remaining, buffer).await.map_err(crate::Error::caused_by)?;
            buffer = new_buffer;

            if bytes_read == 0 {
                return Err(crate::Error::caused_by(
                    "source was closed before exact number of bytes could be read",
                ));
            }
        }

        assert_eq!(buffer.len(), len);
        Ok(buffer.into_view())
    }

    #[cfg(any(test, feature = "futures-stream"))]
    fn into_futures_stream(self) -> Pin<Box<ReadAsFuturesStream<Self>>>
    where
        Self: Sized,
    {
        ReadAsFuturesStream::new(self)
    }
}
