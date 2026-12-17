// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// If a `BytesView` or `BytesBuf` needs to track no more than this many spans, its metadata
/// (and only its metadata) will be entirely allocated inline, without a separate heap allocation.
///
/// This is contractually PRIVATE but is marked `pub` so benchmarks can reference it.
#[doc(hidden)]
pub const MAX_INLINE_SPANS: usize = 8;
