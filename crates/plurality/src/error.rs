// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::error::Error;
use core::fmt;

/// Why a [`Pool`](crate::Pool) allocation failed.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ErrorKind {
    /// A configured capacity limit was reached: a pool's chunk-growth limit
    /// (the `max_chunks` cap, or, for an unbounded pool, the addressable
    /// slot-index ceiling), or a multi pool's `max_layouts` limit on the number
    /// of internal layout pools.
    CapacityExhausted,
    /// The requested routing layout cannot be represented as a pool slot.
    UnrepresentableLayout,
    /// The pool could not obtain memory needed for its own use.
    AllocatorFailed,
}

/// The error returned by the fallible `try_alloc_*` methods of
/// [`Pool`](crate::Pool), [`LocalPool`](crate::LocalPool),
/// [`MultiPool`](crate::MultiPool), and
/// [`LocalMultiPool`](crate::LocalMultiPool).
///
/// Capacity exhaustion covers growth and layout limits, plus unrepresentable
/// routing layouts. Allocator failure covers missing pool memory and
/// unrepresentable one-slot chunks. Use
/// [`is_capacity_exhausted`](Self::is_capacity_exhausted) and
/// [`is_allocator_failure`](Self::is_allocator_failure) to distinguish them.
///
/// Like [`core::alloc::AllocError`], this carries no backtrace or source error.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct AllocError {
    kind: ErrorKind,
}

impl AllocError {
    /// The pool reached its capacity limit (see [`is_capacity_exhausted`]).
    ///
    /// [`is_capacity_exhausted`]: Self::is_capacity_exhausted
    pub(crate) const CAPACITY_EXHAUSTED: Self = Self {
        kind: ErrorKind::CapacityExhausted,
    };

    /// The requested layout cannot be represented as a pool slot.
    pub(crate) const UNREPRESENTABLE_LAYOUT: Self = Self {
        kind: ErrorKind::UnrepresentableLayout,
    };

    /// The pool could not obtain required memory (see
    /// [`is_allocator_failure`]).
    ///
    /// [`is_allocator_failure`]: Self::is_allocator_failure
    pub(crate) const ALLOCATOR_FAILED: Self = Self {
        kind: ErrorKind::AllocatorFailed,
    };

    /// Returns `true` if the pool cannot satisfy the request within its capacity.
    ///
    /// Capacity exhaustion occurs when a pool cannot grow further, a
    /// [`MultiPool`](crate::MultiPool) reaches its `max_layouts` limit, or a
    /// requested layout cannot be represented as a routing key after
    /// slot-metadata alignment. Unlike cap-based exhaustion, changing capacity
    /// limits cannot make such a layout representable. [`Display`](fmt::Display)
    /// identifies layout representation as the cause.
    #[must_use]
    pub fn is_capacity_exhausted(self) -> bool {
        matches!(self.kind, ErrorKind::CapacityExhausted | ErrorKind::UnrepresentableLayout)
    }

    /// Returns `true` if the pool could not obtain required memory.
    ///
    /// This classification includes failure to obtain required chunk or metadata
    /// memory. It also covers a [`MultiPool`](crate::MultiPool) that has a
    /// representable routing key for which not even a one-slot chunk
    /// [`Layout`](core::alloc::Layout) can be represented.
    #[must_use]
    pub fn is_allocator_failure(self) -> bool {
        matches!(self.kind, ErrorKind::AllocatorFailed)
    }
}

impl fmt::Display for AllocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            ErrorKind::CapacityExhausted => "the pool reached its maximum capacity",
            ErrorKind::UnrepresentableLayout => "the requested layout cannot be represented as a pool slot",
            ErrorKind::AllocatorFailed => "the pool could not obtain required memory",
        })
    }
}

impl Error for AllocError {}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::AllocError;

    #[test]
    fn unrepresentable_layout_is_capacity_exhaustion_with_a_distinct_message() {
        let error = AllocError::UNREPRESENTABLE_LAYOUT;
        let message = error.to_string();

        assert!(error.is_capacity_exhausted());
        assert!(!error.is_allocator_failure());
        assert_eq!(message, "the requested layout cannot be represented as a pool slot");
        assert_ne!(message, AllocError::CAPACITY_EXHAUSTED.to_string());
        assert_ne!(message, AllocError::ALLOCATOR_FAILED.to_string());
    }
}
