// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
use std::any::type_name;
use std::convert::Infallible;
use std::num::NonZero;

use bytesbuf::{BytesBuf, BytesView};

use crate::Read;

const PREFERRED_READ_SIZE: usize = 100;

fn read_size(requested: usize, remaining: usize, maximum: Option<NonZero<usize>>) -> usize {
    requested.min(remaining).min(maximum.map_or(usize::MAX, NonZero::get))
}

#[test]
fn unlimited_fake_read_plan_preserves_the_full_usize_range() {
    assert_eq!(read_size(usize::MAX, usize::MAX, None), usize::MAX);
    assert_eq!(read_size(usize::MAX, 17, None), 17);
    assert_eq!(read_size(11, usize::MAX, None), 11);
    assert_eq!(read_size(usize::MAX, usize::MAX, NonZero::new(23)), 23);
    assert_eq!(read_size(0, usize::MAX, None), 0);
}

/// A [`Read`] that reads from a [`BytesView`].
///
/// Intended for tests and examples.
#[derive(Debug)]
pub struct FakeRead {
    contents: BytesView,
    max_read_size: Option<NonZero<usize>>,
}

impl FakeRead {
    /// Starts building a new `FakeRead`.
    #[must_use]
    pub fn builder() -> FakeReadBuilder {
        FakeReadBuilder {
            contents: None,
            max_read_size: None,
        }
    }

    /// Creates a new `FakeRead` with the given contents and default configuration.
    #[must_use]
    pub fn new(contents: BytesView) -> Self {
        Self::builder().contents(contents).build()
    }

    /// Reads at most `len` bytes into `into`.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        mut into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        let bytes_to_read = read_size(len, self.contents.len(), self.max_read_size);
        if bytes_to_read == 0 {
            return Ok((0, into));
        }
        let data_to_read = self.contents.range(0..bytes_to_read);
        into.put_bytes(data_to_read);
        self.contents.advance(bytes_to_read);
        Ok((bytes_to_read, into))
    }

    /// Reads an implementation-chosen number of bytes into `into`.
    ///
    /// # Errors
    ///
    /// This call never fails.
    pub async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        let previous_len = into.len();
        self.read_at_most_into(PREFERRED_READ_SIZE, into)
            .await
            .inspect(|result| debug_assert_eq!(previous_len + result.0, result.1.len()))
    }

    /// Reads an implementation-chosen number of bytes into a new [`BytesBuf`].
    ///
    /// # Errors
    ///
    /// This call never fails.
    pub async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
        Ok(self.read_at_most_into(PREFERRED_READ_SIZE, BytesBuf::new()).await?.1)
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Read for FakeRead {
    type Error = Infallible;

    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(len, into).await
    }

    async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_more_into(into).await
    }

    async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
        self.read_any().await
    }
}

/// Builder for [`FakeRead`].
#[derive(Debug)]
pub struct FakeReadBuilder {
    contents: Option<BytesView>,
    max_read_size: Option<NonZero<usize>>,
}

impl FakeReadBuilder {
    /// Sets the data to return from read operations. Mandatory.
    #[must_use]
    pub fn contents(mut self, contents: BytesView) -> Self {
        self.contents = Some(contents);
        self
    }

    /// Restricts each read operation to at most `max_read_size` bytes.
    #[must_use]
    pub fn max_read_size(mut self, max_read_size: NonZero<usize>) -> Self {
        self.max_read_size = Some(max_read_size);
        self
    }

    /// Builds the [`FakeRead`].
    ///
    /// # Panics
    ///
    /// Panics if [`contents`](Self::contents) was not set.
    #[must_use]
    pub fn build(self) -> FakeRead {
        assert!(self.contents.is_some(), "{} requires a sequence to be set", type_name::<Self>());
        FakeRead {
            contents: self.contents.expect("guarded by assertion above"),
            max_read_size: self.max_read_size,
        }
    }
}
