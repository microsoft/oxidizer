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
    pub const fn new() -> Self {
        Self {
            field_count: FieldCount::Flexible,
            has_headers: true,
            output_chunk_size: DEFAULT_OUTPUT_CHUNK_SIZE,
        }
    }

    /// Configure field-count rules.
    #[must_use]
    pub const fn field_count(mut self, field_count: FieldCount) -> Self {
        self.field_count = field_count;
        self
    }

    /// Configure automatic headers for the first Serde-serialized struct, and
    /// for the whole-document generation entry points.
    ///
    /// [`crate::encode_to_vec`] and its siblings write a header record from
    /// [`crate::encoding::CsvEncode::field_names`] when this is set. It has no
    /// effect on the per-record native or untyped emitter methods, which never
    /// write a header unless asked. Enabled by default.
    #[must_use]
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
    pub const fn output_chunk_size(mut self, size: NonZeroUsize) -> Self {
        self.output_chunk_size = size;
        self
    }

    /// Configured output chunk size, in bytes.
    #[must_use]
    pub const fn chunk_size(self) -> NonZeroUsize {
        self.output_chunk_size
    }

    pub(crate) fn validate(self) -> Result<(), Error> {
        super::buffer_capacity::validate_buffer_capacity(self.output_chunk_size.get())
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
