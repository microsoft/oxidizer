// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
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
    /// Reads at most `len` bytes into a new buffer.
    async fn read_at_most(&mut self, len: usize) -> Result<BytesView, crate::Error>;

    /// Reads exactly `len` bytes into a new buffer.
    async fn read_exactly(&mut self, len: usize) -> Result<BytesView, crate::Error>;

    /// Conditionally reads at most `len` bytes into a new buffer.
    async fn read_at_most_while<F>(&mut self, len: usize, inspect_fn: F) -> Result<(BytesView, BytesBuf), crate::Error>
    where
        F: FnMut(BytesView) -> ReadInspectDecision + Send;

    /// Conditionally reads at most `len` bytes into the provided buffer.
    ///
    /// # Panics
    ///
    /// Panics if `into.len() >= len`.
    async fn read_at_most_into_while<A, F>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
        inspect_fn: F,
    ) -> Result<(BytesView, BytesBuf<A>), crate::Error>
    where
        A: Allocator + Clone + Send + 'static,
        F: FnMut(BytesView) -> ReadInspectDecision + Send;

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
    async fn read_at_most(&mut self, len: usize) -> Result<BytesView, crate::Error> {
        self.read_at_most_into(len, BytesBuf::new())
            .await
            .map(|(_bytes_read, buffer)| buffer.into_view())
            .map_err(crate::Error::caused_by)
    }

    async fn read_exactly(&mut self, len: usize) -> Result<BytesView, crate::Error> {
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

    async fn read_at_most_while<F>(&mut self, len: usize, inspect_fn: F) -> Result<(BytesView, BytesBuf), crate::Error>
    where
        F: FnMut(BytesView) -> ReadInspectDecision + Send,
    {
        self.read_at_most_into_while(len, BytesBuf::new(), inspect_fn).await
    }

    async fn read_at_most_into_while<A, F>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
        mut inspect_fn: F,
    ) -> Result<(BytesView, BytesBuf<A>), crate::Error>
    where
        A: Allocator + Clone + Send + 'static,
        F: FnMut(BytesView) -> ReadInspectDecision + Send,
    {
        assert!(into.len() < len, "bytes already present must be smaller than len");

        while into.len() < len {
            let remaining = len.checked_sub(into.len()).expect("guarded by loop condition");

            let (bytes_read, new_into) = self.read_at_most_into(remaining, into).await.map_err(crate::Error::caused_by)?;
            into = new_into;

            if bytes_read == 0 {
                return Err(crate::Error::caused_by("source was closed before conditional read was completed"));
            }

            match inspect_fn(into.peek()) {
                ReadInspectDecision::ContinueRead => {}
                ReadInspectDecision::Complete(bytes) => {
                    return Ok((into.consume(bytes), into));
                }
                ReadInspectDecision::Failed(err) => {
                    return Err(crate::Error::caused_by(err));
                }
            }
        }

        Err(crate::Error::caused_by("byte budget exceeded while performing conditional read"))
    }

    #[cfg(any(test, feature = "futures-stream"))]
    fn into_futures_stream(self) -> Pin<Box<ReadAsFuturesStream<Self>>>
    where
        Self: Sized,
    {
        ReadAsFuturesStream::new(self)
    }
}

/// A flow control decision made during conditional reads.
#[derive(Debug)]
#[expect(
    clippy::exhaustive_enums,
    reason = "not designed for extensibility; we accept that any change will be breaking"
)]
pub enum ReadInspectDecision {
    /// Continues reading.
    ContinueRead,

    /// Completes reading from the stream, consuming the indicated number of bytes.
    Complete(usize),

    /// Stops reading and signals the provided error as the result.
    Failed(Box<dyn std::error::Error + Send + Sync>),
}
