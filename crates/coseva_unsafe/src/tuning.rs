// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile-time overrides used only by the on-demand threshold benchmarks.

#![expect(clippy::panic, reason = "invalid compile-time benchmark overrides must fail loudly")]

#[must_use]
pub const fn threshold(raw: Option<&str>, default: usize, minimum: usize, maximum: usize, multiple: usize) -> usize {
    let Some(raw) = raw else {
        return default;
    };
    let bytes = raw.as_bytes();
    assert!(!bytes.is_empty(), "empty benchmark threshold");
    let mut value = 0_usize;
    let mut index = 0;
    while index < bytes.len() {
        let digit = bytes[index];
        assert!(digit >= b'0' && digit <= b'9', "invalid benchmark threshold");
        value = match value.checked_mul(10) {
            Some(value) => value,
            None => panic!("benchmark threshold overflow"),
        };
        value = match value.checked_add((digit - b'0') as usize) {
            Some(value) => value,
            None => panic!("benchmark threshold overflow"),
        };
        index += 1;
    }
    assert!(value >= minimum && value <= maximum, "benchmark threshold out of range");
    assert!(value.is_multiple_of(multiple), "unaligned benchmark threshold");
    value
}

#[cfg(test)]
mod tests {
    use super::threshold;

    #[test]
    fn parses_threshold_and_preserves_default() {
        assert_eq!(threshold(None, 64, 32, 512, 32), 64);
        assert_eq!(threshold(Some("128"), 64, 32, 512, 32), 128);
    }

    #[test]
    #[should_panic(expected = "unaligned")]
    fn rejects_partial_kernel_blocks() {
        let _ = threshold(Some("65"), 64, 32, 512, 32);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn rejects_unsafe_kernel_limit() {
        let _ = threshold(Some("16384"), 4096, 64, 8192, 64);
    }

    #[test]
    #[should_panic(expected = "invalid")]
    fn rejects_non_numeric_override() {
        let _ = threshold(Some("32x"), 64, 32, 512, 32);
    }

    #[test]
    #[should_panic(expected = "benchmark threshold overflow")]
    fn rejects_decimal_multiplication_overflow() {
        let raw = alloc::format!("{}0", usize::MAX);
        let _ = threshold(Some(&raw), 64, 0, usize::MAX, 1);
    }

    #[test]
    #[should_panic(expected = "benchmark threshold overflow")]
    fn rejects_decimal_addition_overflow() {
        let raw = alloc::format!("{}9", usize::MAX / 10);
        let _ = threshold(Some(&raw), 64, 0, usize::MAX, 1);
    }
}
