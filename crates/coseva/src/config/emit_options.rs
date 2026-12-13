// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;

use super::{DEFAULT_OUTPUT_CHUNK_SIZE, FieldCount, WriteHeaders};
use crate::error::Error;

/// Per-session writer configuration, independent of the CSV format.
///
/// Pair this with a [`FormatOptions`](super::FormatOptions) when constructing a
/// writer, for example with [`crate::stream::RecordWriter::with_options`] or
/// [`crate::stream::adapters::BytesWriter::with_options`].
///
/// # Untrusted deserialized configuration
///
/// When the `serde` feature is enabled, deserializing `EmitOptions` validates
/// that `output_chunk_size` is in `1..=isize::MAX` but does not impose
/// application-specific memory budgets. If you deserialize options from an
/// untrusted source, clamp `output_chunk_size` before constructing a writer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[cfg_attr(
    any(test, feature = "serde"),
    serde(into = "super::serde::EmitData", try_from = "super::serde::EmitData")
)]
pub struct EmitOptions {
    field_count: FieldCount,
    has_headers: bool,
    output_chunk_size: NonZeroUsize,
}

impl EmitOptions {
    /// Start with flexible field counts, automatic Serde headers, and 64 KiB output chunks.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self {
            field_count: FieldCount::Flexible,
            has_headers: true,
            output_chunk_size: DEFAULT_OUTPUT_CHUNK_SIZE,
        }
    }

    /// Configure field-count rules.
    #[must_use]
    #[inline]
    pub const fn field_count(mut self, field_count: FieldCount) -> Self {
        self.field_count = field_count;
        self
    }

    /// Configure automatic headers for the first Serde-serialized struct, and
    /// for the whole-document generation entry points.
    ///
    /// [`crate::encode_to_vec`] and its siblings write a header record from
    /// [`crate::encoding::CsvEncode::field_names`] when this is set. On
    /// streaming writers, only the first successfully Serde-serialized value
    /// consumes automatic header generation, emitting a header only when that
    /// value is a named struct. Non-Serde pushes (including manual headers) do
    /// not consume that opportunity, so serialize the intended struct first or
    /// set [`WriteHeaders::None`] when mixing manual headers or ordinary
    /// pushes. Enabled by default.
    #[must_use]
    #[inline]
    pub const fn headers(mut self, headers: WriteHeaders) -> Self {
        self.has_headers = matches!(headers, WriteHeaders::Auto);
        self
    }

    /// Set the target output chunk size, in bytes.
    ///
    /// Full chunks yielded by [`crate::stream::RecordWriter`] and flushed by
    /// `IoWriter` (when `std` is enabled) have this length. The final partial
    /// chunk can be shorter. Defaults to 65,536 bytes (64 KiB).
    #[must_use]
    #[inline]
    pub const fn output_chunk_size(mut self, size: NonZeroUsize) -> Self {
        self.output_chunk_size = size;
        self
    }

    /// Configured output chunk size, in bytes.
    #[must_use]
    #[inline]
    pub const fn chunk_size(self) -> NonZeroUsize {
        self.output_chunk_size
    }

    pub(crate) fn validate(self) -> Result<(), Error> {
        let _ = super::buffer_capacity::validate_buffer_capacity(self.output_chunk_size.get())?;
        Ok(())
    }

    pub(crate) const fn field_count_policy(self) -> FieldCount {
        self.field_count
    }

    pub(crate) const fn writes_headers(self) -> bool {
        self.has_headers
    }
}

impl Default for EmitOptions {
    fn default() -> Self {
        Self::new()
    }
}
