// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
use std::convert::Infallible;
use std::future::ready;

use bytesbuf::{BytesBuf, BytesView};

use crate::{Read, Write};

/// A [`Read`] and [`Write`] that discards writes and always reads 0 bytes.
#[derive(Debug, Default)]
pub struct Null;

impl Null {
    /// Starts building a new `Null`.
    #[must_use]
    pub fn builder() -> NullBuilder {
        NullBuilder
    }

    /// Creates a new `Null`.
    #[must_use]
    pub fn new() -> Self {
        Self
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
    pub async fn read_more_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        Ok((0, into))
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
    pub async fn read_any(&mut self) -> Result<BytesBuf, Infallible> {
        Ok(BytesBuf::new())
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
    pub fn build(self) -> Null {
        Null
    }
}
