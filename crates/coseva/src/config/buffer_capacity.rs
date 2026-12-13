// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;

use crate::error::{Error, ErrorKind};

/// Input buffer a reading parser allocates unless the caller sets one.
///
/// A larger buffer refills less often. A smaller buffer costs less to set up
/// and holds less memory per parser. The default of `std` `BufReader` and the
/// reader in the `csv` crate is 8 KiB. PERF.md ("Read throughput") compares the
/// two crates at 8 KiB. No benchmark measures another size, so this value is
/// unmeasured.
pub(super) const DEFAULT_READ_BUFFER_BYTES: usize = 8 * 1024;
/// Default output chunk size in bytes for streaming writers (64 KiB).
pub(super) const DEFAULT_OUTPUT_CHUNK_SIZE: NonZeroUsize = NonZeroUsize::new(65_536).expect("65536 is non-zero");

pub(super) fn validate_buffer_capacity(capacity: usize) -> Result<(), Error> {
    if capacity == 0 {
        return Err(Error::detailed(
            ErrorKind::Configuration,
            "buffer capacity must be greater than zero",
        ));
    }
    if capacity > isize::MAX as usize {
        return Err(Error::detailed(
            ErrorKind::Configuration,
            "buffer capacity exceeds the platform allocation limit",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_enforces_both_capacity_boundaries_with_specific_errors() {
        let zero = validate_buffer_capacity(0).expect_err("zero is unusable");
        assert_eq!(zero.to_string(), "buffer capacity must be greater than zero");

        validate_buffer_capacity(isize::MAX as usize).expect("isize::MAX is permitted");
        let oversized = validate_buffer_capacity(isize::MAX as usize + 1).expect_err("past isize::MAX");
        assert_eq!(oversized.to_string(), "buffer capacity exceeds the platform allocation limit");
    }
}
