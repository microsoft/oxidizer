// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared filter benchmark fixtures and predicate literals.

/// The bytes between the first and last fields.
pub(crate) const MIDDLE: &[u8] = b",Massachusetts,4500000,42.3601,-71.0589,";

/// Column 0 of a record the predicates match.
pub(crate) const EARLY_HIT: &[u8] = b"Boston";

/// Column 0 of a record they do not, the same length as [`EARLY_HIT`].
pub(crate) const EARLY_MISS: &[u8] = b"Austin";

/// Column 5 of a record the predicates match.
pub(crate) const LATE_HIT: &[u8] = b"true";

/// Column 5 of a record they do not, the same length as [`LATE_HIT`].
pub(crate) const LATE_MISS: &[u8] = b"nope";

/// The width of one record, fixed because both hit/miss pairs agree.
pub(crate) const ROW_LEN: usize = EARLY_HIT.len() + MIDDLE.len() + LATE_HIT.len() + 1;

/// The number of records every short-corpus case scans.
pub(crate) const ROWS: usize = 1000;

/// The early-column needle, present in [`EARLY_HIT`] and absent from
/// [`EARLY_MISS`].
pub(crate) const EARLY_NEEDLE: &[u8] = b"osto";

/// The late-column needle, present in [`LATE_HIT`] and absent from
/// [`LATE_MISS`].
pub(crate) const LATE_NEEDLE: &[u8] = b"tru";

/// A needle at least eight bytes long, in column 1 of every record.
pub(crate) const LONG_NEEDLE: &[u8] = b"achusetts";

/// The filler column that makes a long record long.
///
/// It carries neither a separator nor a terminator, so one record spans many
/// vector blocks and a skipped record forces the scan to cross all of them.
pub(crate) const LONG_FILL: usize = 2000;

/// The width of one long record: predicate column, filler column, flag column.
pub(crate) const LONG_ROW_LEN: usize = EARLY_HIT.len() + 1 + LONG_FILL + 1 + LATE_HIT.len() + 1;

/// The number of long records, chosen to keep the corpus near the 256 KiB the
/// shared document budget uses.
pub(crate) const LONG_ROWS: usize = 128;

/// A corpus of `N / ROW_LEN` records in which every `STRIDE`-th one matches.
///
/// The length is a const parameter rather than computed from [`ROWS`] so that
/// the buffer is not a concrete large array at the point it is declared, which
/// is the same shape `fixture.rs` uses.
pub(crate) const fn corpus<const N: usize, const STRIDE: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut record = 0;
    while record * ROW_LEN < N {
        let matches = record % STRIDE == 0;
        let city = if matches { EARLY_HIT } else { EARLY_MISS };
        let flag = if matches { LATE_HIT } else { LATE_MISS };
        let base = record * ROW_LEN;
        let mut index = 0;
        while index < EARLY_HIT.len() {
            out[base + index] = city[index];
            index += 1;
        }
        let mut offset = 0;
        while offset < MIDDLE.len() {
            out[base + EARLY_HIT.len() + offset] = MIDDLE[offset];
            offset += 1;
        }
        let flag_base = base + EARLY_HIT.len() + MIDDLE.len();
        offset = 0;
        while offset < LATE_HIT.len() {
            out[flag_base + offset] = flag[offset];
            offset += 1;
        }
        out[flag_base + LATE_HIT.len()] = b'\n';
        record += 1;
    }
    out
}

pub(crate) static ALL: [u8; ROW_LEN * ROWS] = corpus::<{ ROW_LEN * ROWS }, 1>();
pub(crate) static HUNDREDTH: [u8; ROW_LEN * ROWS] = corpus::<{ ROW_LEN * ROWS }, 100>();
pub(crate) static THOUSANDTH: [u8; ROW_LEN * ROWS] = corpus::<{ ROW_LEN * ROWS }, 1000>();

/// A corpus of long records in which every `STRIDE`-th one matches.
///
/// The filler column is left as the `x` the array is initialized with, so the
/// only structural bytes in a record are its two separators and its ending.
pub(crate) const fn long_corpus<const N: usize, const STRIDE: usize>() -> [u8; N] {
    let mut out = [b'x'; N];
    let mut record = 0;
    while record * LONG_ROW_LEN < N {
        let matches = record % STRIDE == 0;
        let city = if matches { EARLY_HIT } else { EARLY_MISS };
        let flag = if matches { LATE_HIT } else { LATE_MISS };
        let base = record * LONG_ROW_LEN;
        let mut index = 0;
        while index < EARLY_HIT.len() {
            out[base + index] = city[index];
            index += 1;
        }
        out[base + EARLY_HIT.len()] = b',';
        let flag_base = base + EARLY_HIT.len() + 1 + LONG_FILL;
        out[flag_base] = b',';
        let mut offset = 0;
        while offset < LATE_HIT.len() {
            out[flag_base + 1 + offset] = flag[offset];
            offset += 1;
        }
        out[flag_base + 1 + LATE_HIT.len()] = b'\n';
        record += 1;
    }
    out
}

pub(crate) static LONG_ALL: [u8; LONG_ROW_LEN * LONG_ROWS] = long_corpus::<{ LONG_ROW_LEN * LONG_ROWS }, 1>();
pub(crate) static LONG_SPARSE: [u8; LONG_ROW_LEN * LONG_ROWS] = long_corpus::<{ LONG_ROW_LEN * LONG_ROWS }, LONG_ROWS>();
