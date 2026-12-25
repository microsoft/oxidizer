// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use smallvec::SmallVec;

use crate::MAX_INLINE_SPANS;
use crate::block::BlockHandle;

/// Pins backing memory capacity while alive.
///
/// Prevents memory capacity from being released while the guard is alive.
/// Call [`BytesView::extend_lifetime()`][1] or [`BytesBuf::extend_lifetime()`][2] to obtain
/// an instance.
///
/// Non-generic and `'static` so any async I/O driver can pin buffers from any allocator
/// across asynchronous DMA operations and cancellation without knowing the buffer's
/// allocator type.
///
/// [1]: crate::BytesView::extend_lifetime
/// [2]: crate::BytesBuf::extend_lifetime
#[derive(Debug)]
#[must_use]
pub struct MemoryGuard {
    _handles: SmallVec<[BlockHandle; MAX_INLINE_SPANS]>,
}

impl MemoryGuard {
    /// Creates a new memory guard for the provided block handles.
    pub(crate) fn new(handles: impl IntoIterator<Item = BlockHandle>) -> Self {
        Self {
            _handles: handles.into_iter().collect(),
        }
    }
}

impl Default for MemoryGuard {
    /// Creates a memory guard that does not guard any memory capacity.
    fn default() -> Self {
        Self::new([])
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    #[expect(clippy::used_underscore_binding, reason = "Verifies empty default state")]
    #[test]
    fn default_creates_empty_guard() {
        let guard = MemoryGuard::default();
        assert!(guard._handles.is_empty());
    }
}
