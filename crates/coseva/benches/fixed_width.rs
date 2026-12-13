// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared compile-time fixed-width CSV corpus builders for the width suites.
//!
//! Every width-parameterized suite (`mapping`, `startup`, and `materialization`)
//! uses the same four-byte column names `c000`..`cNNN` and five-byte numeric
//! values `10_000 + index * 137`, while keeping its own row count, header
//! presence, decode target, and measured benchmark bodies local.

/// Fixed width of column names (`c000`..`c999`).
pub(crate) const NAME_LEN: usize = 4;

/// Fixed width of every numeric field value (`10000`..).
pub(crate) const VALUE_LEN: usize = 5;

/// Deterministic value carried by column `index` across every width suite.
pub(crate) const fn value(index: usize) -> u64 {
    (10_000 + index * 137) as u64
}

/// Encoded byte length of a header row with `columns` four-byte names.
pub(crate) const fn header_len(columns: usize) -> usize {
    columns * (NAME_LEN + 1)
}

/// Encoded byte length of a data row with `columns` five-byte values.
pub(crate) const fn row_len(columns: usize) -> usize {
    columns * (VALUE_LEN + 1)
}

/// Build a fixed-width header row `c000,c001,...,cNNN\n` at compile time.
#[expect(clippy::cast_possible_truncation, reason = "each decimal digit is in 0..10")]
pub(crate) const fn header<const COLUMNS: usize, const LEN: usize>() -> [u8; LEN] {
    assert!(COLUMNS <= 1_000, "three-digit column names support at most 1,000 columns");
    assert!(LEN == header_len(COLUMNS), "header buffer length must match COLUMNS");
    let mut out = [0_u8; LEN];
    let mut index = 0;
    while index < COLUMNS {
        let base = index * (NAME_LEN + 1);
        out[base] = b'c';
        out[base + 1] = b'0' + ((index / 100) % 10) as u8;
        out[base + 2] = b'0' + ((index / 10) % 10) as u8;
        out[base + 3] = b'0' + (index % 10) as u8;
        out[base + 4] = if index + 1 == COLUMNS { b'\n' } else { b',' };
        index += 1;
    }
    out
}

/// Build a fixed-width data row of `COLUMNS` five-byte decimal values at compile time.
pub(crate) const fn row<const COLUMNS: usize, const LEN: usize>() -> [u8; LEN] {
    assert!(LEN == row_len(COLUMNS), "row buffer length must match COLUMNS");
    let mut out = [0_u8; LEN];
    let mut index = 0;
    while index < COLUMNS {
        let base = index * (VALUE_LEN + 1);
        let mut remaining = value(index);
        let mut digit = VALUE_LEN;
        while digit > 0 {
            digit -= 1;
            out[base + digit] = b'0' + (remaining % 10) as u8;
            remaining /= 10;
        }
        out[base + VALUE_LEN] = if index + 1 == COLUMNS { b'\n' } else { b',' };
        index += 1;
    }
    out
}

/// Assemble a headless corpus of repeated `row` copies at compile time.
pub(crate) const fn headless_corpus<const ROW_LEN: usize, const TOTAL_LEN: usize>(row: &[u8; ROW_LEN]) -> [u8; TOTAL_LEN] {
    assert!(TOTAL_LEN.is_multiple_of(ROW_LEN), "corpus length must be a whole number of rows");
    let mut out = [0_u8; TOTAL_LEN];
    let mut index = 0;
    while index < TOTAL_LEN {
        out[index] = row[index % ROW_LEN];
        index += 1;
    }
    out
}

/// Assemble a headed corpus of one `header` followed by repeated `row` copies at compile time.
pub(crate) const fn headed_corpus<const HEADER_LEN: usize, const ROW_LEN: usize, const TOTAL_LEN: usize>(
    header: &[u8; HEADER_LEN],
    row: &[u8; ROW_LEN],
) -> [u8; TOTAL_LEN] {
    assert!(
        TOTAL_LEN >= HEADER_LEN && (TOTAL_LEN - HEADER_LEN).is_multiple_of(ROW_LEN),
        "corpus length must hold one header plus a whole number of rows"
    );
    let mut out = [0_u8; TOTAL_LEN];
    let mut index = 0;
    while index < HEADER_LEN {
        out[index] = header[index];
        index += 1;
    }
    let mut offset = 0;
    while HEADER_LEN + offset < TOTAL_LEN {
        out[HEADER_LEN + offset] = row[offset % ROW_LEN];
        offset += 1;
    }
    out
}
