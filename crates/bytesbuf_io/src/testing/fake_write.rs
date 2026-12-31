// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::convert::Infallible;

use bytesbuf::{BytesBuf, BytesView};

use crate::Write;

/// A [`Write`] that collects all written data into itself.
///
/// Intended for tests and examples.
#[derive(Debug, Default)]
pub struct FakeWrite {
    contents: BytesBuf,
}

impl FakeWrite {
    /// Starts building a new `FakeWrite`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "FakeWriteBuilder is a unit struct whose Default value is FakeWriteBuilder.")]
    pub fn builder() -> FakeWriteBuilder {
        FakeWriteBuilder
    }

    /// Creates a new `FakeWrite`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "FakeWrite::new delegates directly to Self::default().")]
    pub fn new() -> Self {
        Self::default()
    }

    /// Consumes this writer and returns all bytes written to it.
    #[must_use]
    pub fn into_contents(self) -> BytesView {
        self.contents.into_view()
    }

    /// References the contents written so far.
    #[must_use]
    pub fn contents(&self) -> &BytesBuf {
        &self.contents
    }

    /// Writes `data` into the internal buffer.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
        self.contents.put_bytes(data);
        Ok(())
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Write for FakeWrite {
    type Error = Infallible;

    async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
        self.write(data).await
    }
}

/// Builder for [`FakeWrite`].
#[derive(Debug, Default)]
pub struct FakeWriteBuilder;

impl FakeWriteBuilder {
    /// Builds the [`FakeWrite`].
    #[must_use]
    #[expect(clippy::unused_self, reason = "builder API symmetry")]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "FakeWrite::new() equals FakeWrite::default().")]
    pub fn build(self) -> FakeWrite {
        FakeWrite::new()
    }
}
