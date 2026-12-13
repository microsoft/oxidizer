// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::format;
use core::num::NonZeroUsize;

use crate::error::{Error, ErrorKind};

/// Input buffer a reading parser allocates unless the caller sets one.
///
/// A larger buffer refills less often. A smaller buffer costs less to set up
/// and holds less memory per parser. The default is 8 KiB, matching `std`
/// `BufReader`, the `csv` crate, and the baseline used by the comparative
/// suite in `PERF.md` ("Read throughput"). See `benches/window.rs` for the
/// checked-in sweep of smaller parser capacities down to 32 bytes.
pub(super) const DEFAULT_READ_BUFFER_BYTES: usize = 8 * 1024;
/// Default output chunk size in bytes for streaming writers (64 KiB).
///
/// Chosen as a pragmatic, unmeasured starting point to amortize chunk
/// allocation and sink flushes without pinning a large buffer per writer.
pub(super) const DEFAULT_OUTPUT_CHUNK_SIZE: NonZeroUsize = NonZeroUsize::new(65_536).expect("65536 is non-zero");

/// Validated non-zero buffer capacity within the platform allocation bound
/// (`1..=isize::MAX as usize`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct BufferCapacity(NonZeroUsize);

impl BufferCapacity {
    /// Default validated input buffer capacity (8 KiB).
    #[cfg(test)]
    pub(super) const DEFAULT_READ: Self = Self(NonZeroUsize::new(DEFAULT_READ_BUFFER_BYTES).expect("8 KiB is non-zero"));

    /// Return the validated capacity in bytes.
    #[cfg_attr(
        not(any(test, feature = "std")),
        expect(dead_code, reason = "buffer capacity is read only by std I/O readers")
    )]
    #[inline]
    pub(crate) const fn get(self) -> usize {
        self.0.get()
    }
}

#[cold]
#[inline(never)]
fn zero_buffer_capacity_error() -> Error {
    Error::detailed(
        ErrorKind::Configuration,
        format!("buffer capacity must be greater than zero (got 0, max {})", isize::MAX as usize),
    )
}

#[cold]
#[inline(never)]
fn oversized_buffer_capacity_error(capacity: usize) -> Error {
    Error::detailed(
        ErrorKind::Configuration,
        format!(
            "buffer capacity {capacity} exceeds the platform allocation limit ({})",
            isize::MAX as usize
        ),
    )
}

pub(super) fn validate_buffer_capacity(capacity: usize) -> Result<BufferCapacity, Error> {
    let Some(non_zero) = NonZeroUsize::new(capacity) else {
        return Err(zero_buffer_capacity_error());
    };
    if capacity > isize::MAX as usize {
        return Err(oversized_buffer_capacity_error(capacity));
    }
    Ok(BufferCapacity(non_zero))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_enforces_both_capacity_boundaries_with_specific_errors() {
        let zero = validate_buffer_capacity(0).expect_err("zero is unusable");
        assert_eq!(zero.kind(), ErrorKind::Configuration);
        let zero_msg = zero.to_string();
        assert!(zero_msg.contains("got 0"), "unexpected message: {zero_msg}");
        assert!(
            zero_msg.contains(&(isize::MAX as usize).to_string()),
            "unexpected message: {zero_msg}"
        );

        assert_eq!(
            validate_buffer_capacity(isize::MAX as usize)
                .expect("isize::MAX is permitted")
                .get(),
            isize::MAX as usize
        );
        assert_eq!(BufferCapacity::DEFAULT_READ.get(), DEFAULT_READ_BUFFER_BYTES);
        let too_large = isize::MAX as usize + 1;
        let oversized = validate_buffer_capacity(too_large).expect_err("past isize::MAX");
        assert_eq!(oversized.kind(), ErrorKind::Configuration);
        let oversized_msg = oversized.to_string();
        assert!(
            oversized_msg.contains(&too_large.to_string()),
            "unexpected message: {oversized_msg}"
        );
        assert!(
            oversized_msg.contains(&(isize::MAX as usize).to_string()),
            "unexpected message: {oversized_msg}"
        );
    }
}
