// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared quoted-row benchmark fixtures and expected decoded fields.

/// Unquoted, and byte-for-byte the row every other suite reads.
pub(crate) const PLAIN_ROW: &[u8] = b"Boston,Massachusetts,4500000,42.3601,-71.0589,true\n";

/// Quoted, but with nothing inside the quotes that needs escaping.
pub(crate) const QUOTED_ROW: &[u8] = b"\"Boston\",\"Massachusetts\",4500000,42.3601,-71.0589,true\n";

/// Quoted, with a doubled quote in each text column that must be unescaped.
///
/// `Bo""ton` unescapes to `Bo"ton`, six bytes, exactly as long as `Boston`;
/// `Ma""sachusetts` unescapes to thirteen, exactly as long as `Massachusetts`.
/// That lets all corpora share the same `FIELD_BYTES` total.
pub(crate) const ESCAPED_ROW: &[u8] = b"\"Bo\"\"ton\",\"Ma\"\"sachusetts\",4500000,42.3601,-71.0589,true\n";

/// All six fields are quoted with escaped quotes.
///
/// One record's quote mask holds six separate quoted runs rather than one or
/// two. The vectorized whole-record parser has a distinct branch for decoding
/// masked quoted fields with escapes, and this corpus makes several masked runs
/// land inside a single block.
///
/// Each field unescapes to the same length as the corresponding column in
/// [`PLAIN_ROW`], so this corpus checks against the same field-byte total and a
/// case that skipped unescaping cannot pass.
pub(crate) const DENSE_ROW: &[u8] = b"\"Bo\"\"ton\",\"Ma\"\"sachusetts\",\"45\"\"0000\",\"42\"\"3601\",\"-71\"\"0589\",\"tr\"\"e\"\n";

/// Only the second field is quoted.
///
/// The first field is unquoted, so the record's first byte is not a quote. This
/// is the shape real files most often have — a producer quotes columns that
/// might contain a delimiter and leaves the rest alone — and it exercises
/// interior-quote dispatch that leading-quote corpora cannot reach.
pub(crate) const INTERIOR_ROW: &[u8] = b"Boston,\"Massachusetts\",4500000,42.3601,-71.0589,true\n";

/// Expected decoded fields for [`PLAIN_ROW`], [`QUOTED_ROW`], and [`INTERIOR_ROW`].
pub(crate) const EXPECTED_PLAIN_FIELDS: [&[u8]; 6] = [b"Boston", b"Massachusetts", b"4500000", b"42.3601", b"-71.0589", b"true"];

/// Expected decoded fields for [`ESCAPED_ROW`].
pub(crate) const EXPECTED_ESCAPED_FIELDS: [&[u8]; 6] = [b"Bo\"ton", b"Ma\"sachusetts", b"4500000", b"42.3601", b"-71.0589", b"true"];

/// Expected decoded fields for [`DENSE_ROW`].
pub(crate) const EXPECTED_DENSE_FIELDS: [&[u8]; 6] = [b"Bo\"ton", b"Ma\"sachusetts", b"45\"0000", b"42\"3601", b"-71\"0589", b"tr\"e"];

/// Byte length of [`PLAIN_ROW`].
pub(crate) const PLAIN_LEN: usize = PLAIN_ROW.len();
/// Byte length of [`QUOTED_ROW`].
pub(crate) const QUOTED_LEN: usize = QUOTED_ROW.len();
/// Byte length of [`ESCAPED_ROW`].
pub(crate) const ESCAPED_LEN: usize = ESCAPED_ROW.len();
/// Byte length of [`INTERIOR_ROW`].
pub(crate) const INTERIOR_LEN: usize = INTERIOR_ROW.len();
/// Byte length of [`DENSE_ROW`].
pub(crate) const DENSE_LEN: usize = DENSE_ROW.len();

/// Build a corpus of whole copies of `row` at compile time.
///
/// `N` must be an exact multiple of the row's length, which the statics below
/// guarantee by construction.
pub(crate) const fn corpus<const N: usize>(row: &[u8]) -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < N {
        out[index] = row[index % row.len()];
        index += 1;
    }
    out
}

/// The row shapes a `mixed` corpus cycles through, one of each in this order.
///
/// A full cycle is four records — plain, quoted, interior, escaped — and so
/// [`MIXED_CYCLE_BYTES`] bytes; a mixed corpus is a whole number of these.
pub(crate) const MIXED_ROWS: [&[u8]; 4] = [PLAIN_ROW, QUOTED_ROW, INTERIOR_ROW, ESCAPED_ROW];

/// Expected decoded fields for each row in one [`MIXED_ROWS`] cycle.
pub(crate) const EXPECTED_MIXED_CYCLE: [[&[u8]; 6]; 4] = [
    EXPECTED_PLAIN_FIELDS,
    EXPECTED_PLAIN_FIELDS,
    EXPECTED_PLAIN_FIELDS,
    EXPECTED_ESCAPED_FIELDS,
];

/// Bytes in one full cycle of [`MIXED_ROWS`], i.e. one of each row shape.
pub(crate) const MIXED_CYCLE_BYTES: usize = PLAIN_LEN + QUOTED_LEN + INTERIOR_LEN + ESCAPED_LEN;

/// Build a corpus that interleaves the four row shapes in [`MIXED_ROWS`] order.
///
/// Every real file quotes some rows and not others, so `interior` and `quoted`
/// on their own never exercise the prediction counter arming and decaying
/// against a moving mix of shapes. Because all four shapes yield the same field
/// lengths, the corpus still checks against a single field-byte total. `N` must
/// be an exact multiple of [`MIXED_CYCLE_BYTES`] so the corpus ends on a record
/// boundary.
pub(crate) const fn mixed_corpus<const N: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    let mut row = 0;
    let mut col = 0;
    while index < N {
        let current = MIXED_ROWS[row];
        out[index] = current[col];
        index += 1;
        col += 1;
        if col == current.len() {
            col = 0;
            row += 1;
            if row == MIXED_ROWS.len() {
                row = 0;
            }
        }
    }
    out
}

pub(crate) static PLAIN_1: [u8; PLAIN_LEN] = corpus(PLAIN_ROW);
pub(crate) static PLAIN_10: [u8; PLAIN_LEN * 10] = corpus(PLAIN_ROW);
pub(crate) static PLAIN_100: [u8; PLAIN_LEN * 100] = corpus(PLAIN_ROW);
pub(crate) static PLAIN_1000: [u8; PLAIN_LEN * 1000] = corpus(PLAIN_ROW);

pub(crate) static QUOTED_1: [u8; QUOTED_LEN] = corpus(QUOTED_ROW);
pub(crate) static QUOTED_10: [u8; QUOTED_LEN * 10] = corpus(QUOTED_ROW);
pub(crate) static QUOTED_100: [u8; QUOTED_LEN * 100] = corpus(QUOTED_ROW);
pub(crate) static QUOTED_1000: [u8; QUOTED_LEN * 1000] = corpus(QUOTED_ROW);

pub(crate) static ESCAPED_1: [u8; ESCAPED_LEN] = corpus(ESCAPED_ROW);
pub(crate) static ESCAPED_10: [u8; ESCAPED_LEN * 10] = corpus(ESCAPED_ROW);
pub(crate) static ESCAPED_100: [u8; ESCAPED_LEN * 100] = corpus(ESCAPED_ROW);
pub(crate) static ESCAPED_1000: [u8; ESCAPED_LEN * 1000] = corpus(ESCAPED_ROW);

pub(crate) static DENSE_1: [u8; DENSE_LEN] = corpus(DENSE_ROW);
pub(crate) static DENSE_10: [u8; DENSE_LEN * 10] = corpus(DENSE_ROW);
pub(crate) static DENSE_100: [u8; DENSE_LEN * 100] = corpus(DENSE_ROW);
pub(crate) static DENSE_1000: [u8; DENSE_LEN * 1000] = corpus(DENSE_ROW);

pub(crate) static INTERIOR_1: [u8; INTERIOR_LEN] = corpus(INTERIOR_ROW);
pub(crate) static INTERIOR_10: [u8; INTERIOR_LEN * 10] = corpus(INTERIOR_ROW);
pub(crate) static INTERIOR_100: [u8; INTERIOR_LEN * 100] = corpus(INTERIOR_ROW);
pub(crate) static INTERIOR_1000: [u8; INTERIOR_LEN * 1000] = corpus(INTERIOR_ROW);

// Mixed corpora hold whole cycles of `MIXED_ROWS`, four records to a cycle, so
// every size below is a clean multiple of `MIXED_CYCLE_BYTES` and its record
// count is four times the cycle count.
pub(crate) static MIXED_4: [u8; MIXED_CYCLE_BYTES] = mixed_corpus();
pub(crate) static MIXED_40: [u8; MIXED_CYCLE_BYTES * 10] = mixed_corpus();
pub(crate) static MIXED_100: [u8; MIXED_CYCLE_BYTES * 25] = mixed_corpus();
pub(crate) static MIXED_1000: [u8; MIXED_CYCLE_BYTES * 250] = mixed_corpus();
