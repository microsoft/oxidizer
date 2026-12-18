// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// If a `BytesView` or `BytesBuf` needs to track no more than this many spans, its metadata
/// (and only its metadata) will be entirely allocated inline, without a separate heap allocation.
pub(crate) const MAX_INLINE_SPANS: usize = 8;
