// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
use std::convert::Infallible;
use std::future::ready;

use bytesbuf::{BytesBuf, BytesView};

use crate::{Read, Write};

/// A [`Read`] and [`Write`] that discards writes and reads 0 bytes.
#[derive(Debug, Default)]
pub struct Null;

impl Null {
    /// Starts building a new `Null`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "NullBuilder is a unit struct whose Default value is NullBuilder.")]
    pub fn builder() -> NullBuilder {
        NullBuilder
    }

    /// Creates a new `Null`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Null is a unit struct whose Default value is Null.")]
    pub fn new() -> Self {
        Self
    }

    /// Reads 0 bytes.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        Ok(BytesBuf::new())
    }

    /// Reads 0 bytes into `into`, returning it unchanged.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        Ok((0, into))
    }

    /// Reads 0 bytes into `into`, returning it unchanged.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        Ok((0, into))
    }

    /// Discards the provided data.
    ///
    /// # Errors
    ///
    /// This call never fails.
    #[expect(
        clippy::needless_pass_by_ref_mut,
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "API compatibility between trait and inherent fn"
    )]
    pub async fn write(&mut self, _sequence: BytesView) -> Result<(), Infallible> {
        Ok(())
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Read for Null {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        self.read().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_into(into).await
    }

    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "Null always reads 0 bytes regardless of len.")]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(len, into).await
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Write for Null {
    type Error = Infallible;

    fn write(&mut self, _sequence: BytesView) -> impl Future<Output = Result<(), Infallible>> {
        ready(Ok(()))
    }
}

/// Builder for [`Null`].
#[derive(Debug, Default)]
pub struct NullBuilder;

impl NullBuilder {
    /// Builds the [`Null`].
    #[must_use]
    #[expect(clippy::unused_self, reason = "builder API symmetry")]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Null is a unit struct whose Default value is Null.")]
    pub fn build(self) -> Null {
        Null
    }
}
