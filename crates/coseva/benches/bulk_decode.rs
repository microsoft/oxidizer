// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Decoding a whole source into owned typed structs, the way most callers do.
//!
//! [`decoded_records`] is the bulk entry point: it resolves the target's field
//! mapping against the header once and then yields one independently owned
//! struct per record. Every other decode suite here measures a single record,
//! or `decode_into`'s reuse of one buffer; this one measures the iterator the
//! public API hands out.
//!
//! # The six cases
//!
//! Three shapes crossed with two header orders. `narrow` names eight columns,
//! `wide` names 128, so the per-record cost separates the fixed part of
//! reaching a record from the per-field part of decoding it. Both write every
//! value with five digits. `long` is `narrow` with sixteen-digit values, so it
//! separates the cost of a digit from the cost of a field. `ordered` gives the
//! header in the order the struct declares its fields; `reordered` reverses
//! it, so the resolved mapping is a permutation rather than the identity and
//! every field read jumps.
//!
//! The reordered corpus carries each column's value under its own name, so
//! both orders of a shape produce the same timed aggregate sum. Because an
//! unweighted sum alone cannot catch a permutation among fields, setup also
//! decodes a representative row outside timing and asserts each named field's
//! exact value.
//!
//! `bulk_scalars` adds four-field signed, float, boolean, optional and string
//! records. Its checksum includes every integer byte, float sign bit and
//! string byte. Output vectors are preallocated in setup and retained until
//! teardown, including owned strings.
//!
//! # Results
//!
//! Callgrind instruction counts over 1,000 records, and the marginal per-record
//! cost from the difference between the 100-row and 1,000-row cases.
//!
//! | Case               |       100 |       1000 | Per record |
//! |--------------------|-----------|------------|------------|
//! | `narrow_ordered`   |   116,281 |  1,101,781 |      1,095 |
//! | `narrow_reordered` |   120,549 |  1,142,949 |      1,136 |
//! | `long_ordered`     |   161,170 |  1,546,270 |      1,539 |
//! | `long_reordered`   |   166,038 |  1,593,438 |      1,586 |
//! | `wide_ordered`     | 1,415,409 | 13,596,009 |     13,534 |
//! | `wide_reordered`   | 1,479,231 | 14,238,531 |     14,177 |
//!
//! # What the numbers say
//!
//! The two widths differ by 120 columns and 12,439 instructions, so a decoded
//! five-digit `u64` column costs about 104 instructions and the fixed part of
//! reaching and yielding one owned record is about 265. At eight columns the
//! per-field work is already 76% of the record, so this path is dominated by
//! decoding rather than by the iterator around it.
//!
//! Reordering the header costs 41 instructions per record narrow and 643 wide.
//! That is about 5 per field either way rather than a fixed charge, so what a
//! permuted mapping costs is paid per field read and not once per record.
//!
//! Eleven more digits per field cost `long` 444 instructions per record over
//! `narrow`, about 56 per field. A field of eight digits or more that cannot
//! overflow is parsed eight digits per step. Parsed one digit at a time,
//! `long_ordered` costs 2,144 per record, 131 per field over `narrow`, so the
//! chunked parse saves 58% of the cost of the extra digits and 28% of the
//! record. Fields of up to seven digits, as in `narrow` and `wide`, take the
//! digit loop either way.
//!
//! [`decoded_records`]: coseva::stream::adapters::SliceReader::decoded_records

use coseva::config::{Headers, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const BULK: &str = "bulk";
const SCALARS: &str = "bulk_scalars";

trait ScalarChecksum {
    fn checksum(&self) -> u64;
}

fn bytes_checksum(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(1_u64, |sum, &byte| sum.wrapping_mul(257).wrapping_add(u64::from(byte)))
}

macro_rules! numeric_checksum {
    ($($kind:ty),+ $(,)?) => {
        $(impl ScalarChecksum for $kind {
            fn checksum(&self) -> u64 {
                bytes_checksum(&self.to_le_bytes())
            }
        })+
    };
}

numeric_checksum!(i8, i32, i64, i128, f32, f64);

impl ScalarChecksum for bool {
    fn checksum(&self) -> u64 {
        u64::from(*self)
    }
}

impl<T: ScalarChecksum> ScalarChecksum for Option<T> {
    fn checksum(&self) -> u64 {
        self.as_ref().map_or(17, |value| value.checksum().wrapping_mul(31).wrapping_add(1))
    }
}

impl ScalarChecksum for String {
    fn checksum(&self) -> u64 {
        bytes_checksum(self.as_bytes())
    }
}

// Keep all four fields ordered in the checksum, including all 128 integer bits.
fn scalar_row_checksum<T: ScalarChecksum>(values: [&T; 4]) -> u64 {
    values
        .into_iter()
        .fold(0_u64, |sum, value| sum.wrapping_mul(65599).wrapping_add(value.checksum()))
}

macro_rules! scalar {
    ($module:ident, $identity:ident, $name:literal, $kind:ty, $row:literal, $expected:expr) => {
        mod $module {
            use std::hint::black_box;

            use coseva::encoding::CsvDecode;
            use coseva::format::Csv;
            use coseva::stream::adapters::SliceReader;

            use crate::{options, scalar_row_checksum};

            #[derive(CsvDecode)]
            pub(super) struct Row {
                a: $kind,
                b: $kind,
                c: $kind,
                d: $kind,
            }

            const HEADER: &[u8] = b"a,b,c,d\n";
            const ROW: &[u8] = {
                const TEXT: &str = $row;
                TEXT.as_bytes()
            };

            const fn corpus<const N: usize>() -> [u8; N] {
                let mut out = [0; N];
                let mut at = 0;
                while at < N {
                    out[at] = if at < HEADER.len() {
                        HEADER[at]
                    } else {
                        ROW[(at - HEADER.len()) % ROW.len()]
                    };
                    at += 1;
                }
                out
            }

            pub(super) static ROWS_100: [u8; HEADER.len() + ROW.len() * 100] = corpus();
            pub(super) static ROWS_1000: [u8; HEADER.len() + ROW.len() * 1000] = corpus();

            pub(super) type ScalarState = (SliceReader<'static, Csv>, Vec<Row>, u64, usize);

            pub(super) fn state(input: &'static [u8]) -> ScalarState {
                let rows = (input.len() - HEADER.len()) / ROW.len();
                let expected: [$kind; 4] = $expected;
                let checksum = scalar_row_checksum([&expected[0], &expected[1], &expected[2], &expected[3]]).wrapping_mul(rows as u64);
                let parser =
                    SliceReader::new(black_box(input), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                (parser, Vec::with_capacity(rows), checksum, rows)
            }

            pub(super) fn run(state: ScalarState) -> (u64, SliceReader<'static, Csv>, Vec<Row>) {
                let (mut parser, mut records, expected, rows) = state;
                let mut total = 0_u64;
                for decoded in parser.decoded_records::<Row>() {
                    let row = decoded.unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(scalar_row_checksum([&row.a, &row.b, &row.c, &row.d]));
                    records.push(row);
                }
                assert_eq!(records.len(), rows, "bulk decode missed records");
                assert_eq!(total, expected, "bulk decode read the wrong scalar values");
                (black_box(total), parser, records)
            }
        }

        #[apply(benchmark!)]
        #[metabench::benchmark($identity, SCALARS, $name)]
        #[bench::rows_100(args = ($module::ROWS_100.as_slice()), setup = self::$module::state, teardown = drop_it)]
        #[bench::rows_1000(args = ($module::ROWS_1000.as_slice()), setup = self::$module::state, teardown = drop_it)]
        fn $module(state: $module::ScalarState) -> (u64, SliceReader<'static, Csv>, Vec<$module::Row>) {
            $module::run(state)
        }
    };
}

scalar!(signed_i8, SIGNED_I8, "signed_i8", i8, "-128,127,-1,0\n", [i8::MIN, i8::MAX, -1, 0]);
scalar!(
    signed_i32,
    SIGNED_I32,
    "signed_i32",
    i32,
    "-2147483648,2147483647,-123456789,0\n",
    [i32::MIN, i32::MAX, -123_456_789, 0]
);
scalar!(
    signed_i64,
    SIGNED_I64,
    "signed_i64",
    i64,
    "-9223372036854775808,9223372036854775807,-123456789012345,0\n",
    [i64::MIN, i64::MAX, -123_456_789_012_345, 0]
);
scalar!(
    signed_i128,
    SIGNED_I128,
    "signed_i128",
    i128,
    "-170141183460469231731687303715884105728,170141183460469231731687303715884105727,-123456789012345678901234567890,0\n",
    [i128::MIN, i128::MAX, -123_456_789_012_345_678_901_234_567_890, 0]
);
scalar!(
    float_f32,
    FLOAT_F32,
    "float_f32",
    f32,
    "-12.5,0.125,1.25e3,-0.0\n",
    [-12.5, 0.125, 1250.0, -0.0]
);
scalar!(
    float_f64,
    FLOAT_F64,
    "float_f64",
    f64,
    "-123456789.125,0.0009765625,1.25e12,-0.0\n",
    [-123_456_789.125, 0.000_976_562_5, 1_250_000_000_000.0, -0.0]
);
scalar!(
    boolean,
    BOOLEAN,
    "boolean",
    bool,
    "true,false,false,true\n",
    [true, false, false, true]
);
scalar!(
    optional,
    OPTIONAL,
    "optional_i64",
    Option<i64>,
    "-9223372036854775808,,0,\n",
    [Some(i64::MIN), None, Some(0), None]
);
scalar!(
    string,
    STRING,
    "string",
    String,
    "Montréal,\"東京,港\",\"say \"\"hello\"\"\",🦀\n",
    [
        "Montréal".to_owned(),
        "東京,港".to_owned(),
        "say \"hello\"".to_owned(),
        "🦀".to_owned()
    ]
);

/// The digits every column's value is written with, so a row is fixed width.
const VALUE_LEN: usize = 5;

/// The value carried by the column with index `column`, wherever that column
/// is placed. Keying the value to the name rather than the position is what
/// lets the ordered and reordered corpora share one checksum.
const fn value(column: usize) -> u64 {
    (10_000 + column * 137) as u64
}

/// The digits of the `long` cases' values, wide enough that a parser taking
/// eight digits at a time has whole chunks to take.
const LONG_VALUE_LEN: usize = 16;

/// The value of column `column` in the `long` cases, sixteen digits for every
/// column of [`Narrow`].
const fn long_value(column: usize) -> u64 {
    1_000_000_000_000_000 + column as u64 * 123_456_789_012_345
}

/// Declare a decode target of `u64` columns together with its timed total and
/// untimed per-field verification helper.
macro_rules! target {
    ($name:ident, $($field:ident),+ $(,)?) => {
        #[derive(CsvDecode)]
        struct $name {
            $($field: u64,)+
        }

        impl $name {
            fn total(&self) -> u64 {
                0 $(+ self.$field)+
            }

            fn verify_fields(&self, expected: fn(usize) -> u64) {
                let mut column = 0_usize;
                $(
                    assert_eq!(
                        self.$field,
                        expected(column),
                        "bulk decode assigned the wrong column to {}",
                        stringify!($field),
                    );
                    column += 1;
                )+
                assert!(column > 0, "target must declare at least one field");
            }
        }
    };
}

target!(Narrow, c00, c01, c02, c03, c04, c05, c06, c07);

target!(
    Wide, c000, c001, c002, c003, c004, c005, c006, c007, c008, c009, c010, c011, c012, c013, c014, c015, c016, c017, c018, c019, c020,
    c021, c022, c023, c024, c025, c026, c027, c028, c029, c030, c031, c032, c033, c034, c035, c036, c037, c038, c039, c040, c041, c042,
    c043, c044, c045, c046, c047, c048, c049, c050, c051, c052, c053, c054, c055, c056, c057, c058, c059, c060, c061, c062, c063, c064,
    c065, c066, c067, c068, c069, c070, c071, c072, c073, c074, c075, c076, c077, c078, c079, c080, c081, c082, c083, c084, c085, c086,
    c087, c088, c089, c090, c091, c092, c093, c094, c095, c096, c097, c098, c099, c100, c101, c102, c103, c104, c105, c106, c107, c108,
    c109, c110, c111, c112, c113, c114, c115, c116, c117, c118, c119, c120, c121, c122, c123, c124, c125, c126, c127
);

/// Build the corpus and the decode loop for one width.
///
/// `NAME_LEN` is the width of a column name, which differs between the two
/// widths because 128 columns need three digits and eight need two. `DIGITS`
/// is the width of every value, which `$value` must fill exactly.
macro_rules! width {
    (
        $module:ident, $target:ident, $columns:literal, $name_len:literal,
        $digits:ident, $value:ident
    ) => {
        mod $module {
            use std::hint::black_box;

            use coseva::format::Csv;
            use coseva::stream::adapters::SliceReader;

            use crate::{options, $digits, $target, $value};

            const COLUMNS: usize = $columns;
            const NAME_LEN: usize = $name_len;
            const DIGITS: usize = $digits;
            const HEADER_LEN: usize = COLUMNS * (NAME_LEN + 1);
            const ROW_LEN: usize = COLUMNS * (DIGITS + 1);

            /// Write the decimal name of `column` into `out` at `base`.
            const fn write_name(out: &mut [u8], base: usize, column: usize) {
                out[base] = b'c';
                let mut remaining = column;
                let mut digit = NAME_LEN;
                while digit > 1 {
                    digit -= 1;
                    out[base + digit] = b"0123456789"[remaining % 10];
                    remaining /= 10;
                }
            }

            /// Write the value of `column` into `out` at `base`.
            const fn write_value(out: &mut [u8], base: usize, column: usize) {
                let mut remaining = $value(column);
                let mut digit = DIGITS;
                while digit > 0 {
                    digit -= 1;
                    out[base + digit] = b'0' + (remaining % 10) as u8;
                    remaining /= 10;
                }
            }

            /// The column placed at position `at`, given the ordering.
            const fn placed(at: usize, reversed: bool) -> usize {
                if reversed { COLUMNS - 1 - at } else { at }
            }

            const fn header(reversed: bool) -> [u8; HEADER_LEN] {
                let mut out = [0_u8; HEADER_LEN];
                let mut at = 0;
                while at < COLUMNS {
                    let base = at * (NAME_LEN + 1);
                    write_name(&mut out, base, placed(at, reversed));
                    out[base + NAME_LEN] = if at + 1 == COLUMNS { b'\n' } else { b',' };
                    at += 1;
                }
                out
            }

            const fn row(reversed: bool) -> [u8; ROW_LEN] {
                let mut out = [0_u8; ROW_LEN];
                let mut at = 0;
                while at < COLUMNS {
                    let base = at * (DIGITS + 1);
                    write_value(&mut out, base, placed(at, reversed));
                    out[base + DIGITS] = if at + 1 == COLUMNS { b'\n' } else { b',' };
                    at += 1;
                }
                out
            }

            const fn corpus<const N: usize>(reversed: bool) -> [u8; N] {
                let mut out = [0_u8; N];
                let head = header(reversed);
                let body = row(reversed);
                let mut index = 0;
                while index < HEADER_LEN {
                    out[index] = head[index];
                    index += 1;
                }
                let mut offset = 0;
                while HEADER_LEN + offset < N {
                    out[HEADER_LEN + offset] = body[offset % ROW_LEN];
                    offset += 1;
                }
                out
            }

            pub(super) static ORDERED_100: [u8; HEADER_LEN + ROW_LEN * 100] = corpus(false);
            pub(super) static ORDERED_1000: [u8; HEADER_LEN + ROW_LEN * 1000] = corpus(false);
            pub(super) static REORDERED_100: [u8; HEADER_LEN + ROW_LEN * 100] = corpus(true);
            pub(super) static REORDERED_1000: [u8; HEADER_LEN + ROW_LEN * 1000] = corpus(true);

            /// The sum of every column's value, which one record decodes to.
            const fn per_record() -> u64 {
                let mut total = 0;
                let mut column = 0;
                while column < COLUMNS {
                    total += $value(column);
                    column += 1;
                }
                total
            }

            pub(super) fn state(input: &'static [u8]) -> (SliceReader<'static, Csv>, usize) {
                let mut check_parser =
                    SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                let first = check_parser
                    .decoded_records::<$target>()
                    .next()
                    .expect("bulk fixture must contain at least one row")
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                first.verify_fields($value);

                let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
                (parser, (input.len() - HEADER_LEN) / ROW_LEN)
            }

            pub(super) fn decode(state: (SliceReader<'static, Csv>, usize)) -> (u64, SliceReader<'static, Csv>) {
                let (mut parser, rows) = state;
                let mut total = 0_u64;
                for decoded in parser.decoded_records::<$target>() {
                    let record = decoded.unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                    total = total.wrapping_add(record.total());
                }
                let expected = rows as u64 * per_record();
                assert_eq!(total, expected, "bulk decode aggregate total mismatched");
                (black_box(total), parser)
            }
        }
    };
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::FirstRecord)
}

fn drop_it<T>(value: T) {
    drop(value);
}

width!(narrow, Narrow, 8, 3, VALUE_LEN, value);
width!(wide, Wide, 128, 4, VALUE_LEN, value);
width!(long, Narrow, 8, 3, LONG_VALUE_LEN, long_value);

type State = (SliceReader<'static, Csv>, usize);

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_ORDERED, BULK, "narrow_ordered")]
#[bench::rows_100(args = (narrow::ORDERED_100.as_slice()), setup = narrow::state, teardown = drop_it)]
#[bench::rows_1000(args = (narrow::ORDERED_1000.as_slice()), setup = narrow::state, teardown = drop_it)]
fn narrow_ordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    narrow::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(NARROW_REORDERED, BULK, "narrow_reordered")]
#[bench::rows_100(args = (narrow::REORDERED_100.as_slice()), setup = narrow::state, teardown = drop_it)]
#[bench::rows_1000(args = (narrow::REORDERED_1000.as_slice()), setup = narrow::state, teardown = drop_it)]
fn narrow_reordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    narrow::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_ORDERED, BULK, "long_ordered")]
#[bench::rows_100(args = (long::ORDERED_100.as_slice()), setup = long::state, teardown = drop_it)]
#[bench::rows_1000(args = (long::ORDERED_1000.as_slice()), setup = long::state, teardown = drop_it)]
fn long_ordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    long::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_REORDERED, BULK, "long_reordered")]
#[bench::rows_100(args = (long::REORDERED_100.as_slice()), setup = long::state, teardown = drop_it)]
#[bench::rows_1000(args = (long::REORDERED_1000.as_slice()), setup = long::state, teardown = drop_it)]
fn long_reordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    long::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_ORDERED, BULK, "wide_ordered")]
#[bench::rows_100(args = (wide::ORDERED_100.as_slice()), setup = wide::state, teardown = drop_it)]
#[bench::rows_1000(args = (wide::ORDERED_1000.as_slice()), setup = wide::state, teardown = drop_it)]
fn wide_ordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    wide::decode(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(WIDE_REORDERED, BULK, "wide_reordered")]
#[bench::rows_100(args = (wide::REORDERED_100.as_slice()), setup = wide::state, teardown = drop_it)]
#[bench::rows_1000(args = (wide::REORDERED_1000.as_slice()), setup = wide::state, teardown = drop_it)]
fn wide_reordered(state: State) -> (u64, SliceReader<'static, Csv>) {
    wide::decode(state)
}

suite!(
    NARROW_ORDERED,
    NARROW_REORDERED,
    LONG_ORDERED,
    LONG_REORDERED,
    WIDE_ORDERED,
    WIDE_REORDERED,
    SIGNED_I8,
    SIGNED_I32,
    SIGNED_I64,
    SIGNED_I128,
    FLOAT_F32,
    FLOAT_F64,
    BOOLEAN,
    OPTIONAL,
    STRING
);
