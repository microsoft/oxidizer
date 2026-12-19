// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Maximum number of spans tracked inline by `BytesView`, `BytesBuf`, and `MemoryGuard`
/// without spilling metadata to a separate heap allocation.
///
/// Chosen as `4` so common 1–4 span buffers and views avoid heap allocations while
/// keeping `BytesView` at 112 bytes and `BytesBuf<Global>` at 232 bytes (without `seismograph`).
pub(crate) const MAX_INLINE_SPANS: usize = 4;
