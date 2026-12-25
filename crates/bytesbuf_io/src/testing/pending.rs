// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::alloc::Allocator;
use std::convert::Infallible;
use std::future;

use bytesbuf::{BytesBuf, BytesView};

use crate::{Read, Write};

/// A [`Read`] and [`Write`] whose operations never complete.
#[derive(Debug, Default)]
pub struct Pending;

impl Pending {
    /// Starts building a new `Pending`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "PendingBuilder is a unit struct whose Default value is PendingBuilder.")]
    pub fn builder() -> PendingBuilder {
        PendingBuilder
    }

    /// Creates a new `Pending`.
    #[must_use]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Pending is a unit struct whose Default value is Pending.")]
    pub fn new() -> Self {
        Self
    }

    /// Starts a read operation that never completes.
    ///
    /// # Errors
    ///
    /// Never completes.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::needless_pass_by_ref_mut, reason = "API compatibility between trait and inherent fn")]
    pub async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        future::pending::<()>().await;
        unreachable!();
    }

    /// Starts a read operation that never completes.
    ///
    /// # Errors
    ///
    /// Never completes.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::needless_pass_by_ref_mut, reason = "API compatibility between trait and inherent fn")]
    pub async fn read_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        future::pending::<()>().await;
        unreachable!();
    }

    /// Starts a read operation that never completes.
    ///
    /// # Errors
    ///
    /// Never completes.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::needless_pass_by_ref_mut, reason = "API compatibility between trait and inherent fn")]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "Pending never completes regardless of _len.")]
    pub async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        _len: usize,
        _into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        future::pending::<()>().await;
        unreachable!();
    }

    /// Starts a write operation that never completes.
    ///
    /// # Errors
    ///
    /// Never completes.
    #[cfg_attr(coverage_nightly, coverage(off))]
    #[expect(clippy::needless_pass_by_ref_mut, reason = "API compatibility between trait and inherent fn")]
    pub async fn write(&mut self, _sequence: BytesView) -> Result<(), Infallible> {
        future::pending::<()>().await;
        unreachable!();
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Read for Pending {
    type Error = Infallible;

    async fn read(&mut self) -> Result<BytesBuf, Infallible> {
        self.read().await
    }

    async fn read_into<A: Allocator + Clone + Send + 'static>(&mut self, into: BytesBuf<A>) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_into(into).await
    }

    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "Pending never completes regardless of len.")]
    async fn read_at_most_into<A: Allocator + Clone + Send + 'static>(
        &mut self,
        len: usize,
        into: BytesBuf<A>,
    ) -> Result<(usize, BytesBuf<A>), Infallible> {
        self.read_at_most_into(len, into).await
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
impl Write for Pending {
    type Error = Infallible;

    async fn write(&mut self, data: BytesView) -> Result<(), Infallible> {
        self.write(data).await
    }
}

/// Builder for [`Pending`].
#[derive(Debug, Default)]
pub struct PendingBuilder;

impl PendingBuilder {
    /// Builds the [`Pending`].
    #[must_use]
    #[expect(clippy::unused_self, reason = "builder API symmetry")]
    // #[gamma::skip(fn_value.default, tag = "equivalent", reason = "Pending is a unit struct whose Default value is Pending.")]
    pub fn build(self) -> Pending {
        Pending
    }
}
