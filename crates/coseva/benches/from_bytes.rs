// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Signed conversion loops and UTF-8 conversion through the public trait.
//!
//! Measures [`FromBytes`] across three signed integer widths (`i32`, `i64`,
//! `i128`) and owned [`String`] conversion on both ASCII and multi-byte UTF-8
//! inputs. The 64-bit chunked integer loop keeps sign-aware accumulation, and
//! string conversion calls direct UTF-8 validation without an extra wrapper so
//! both ASCII and non-ASCII inputs preserve exact validation behavior.

use std::hint::black_box;

use coseva::FromBytes;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const CONVERSION: &str = "conversion";

fn integers<T: FromBytes + Into<i128>>(values: &[&[u8]]) -> i128 {
    let mut total = 0_i128;
    for _ in 0..1000 {
        for value in values {
            total = total.wrapping_add(T::from_bytes(black_box(value)).expect("valid integer").into());
        }
    }
    black_box(total)
}

#[apply(benchmark!)]
#[metabench::benchmark(SIGNED_SHORT, CONVERSION, "signed_short")]
fn signed_short() -> i128 {
    let total = integers::<i32>(&[b"-12345", b"67890", b"-2147483648", b"2147483647"]);
    assert_eq!(total, 55_544_000);
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(SIGNED_LONG, CONVERSION, "signed_long")]
fn signed_long() -> i128 {
    let total = integers::<i64>(&[
        b"-123456789012345",
        b"123456789012345",
        b"-9223372036854775808",
        b"9223372036854775807",
    ]);
    assert_eq!(total, -1000);
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(SIGNED_WIDE, CONVERSION, "signed_wide")]
fn signed_wide() -> i128 {
    let total = integers::<i128>(&[b"-123456789012345678901234567890", b"123456789012345678901234567890"]);
    assert_eq!(total, 0);
    total
}

#[apply(benchmark!)]
#[metabench::benchmark(STRINGS, CONVERSION, "strings")]
#[bench::ascii(args = (true))]
#[bench::utf8(args = (false))]
fn strings(ascii: bool) -> usize {
    let text = if ascii {
        "ordinary text ".repeat(20)
    } else {
        "na\u{ef}ve caf\u{e9} ".repeat(20)
    };
    let mut total = 0;
    for _ in 0..1000 {
        let value = String::from_bytes(black_box(text.as_bytes())).expect("valid text");
        total += black_box(value.len());
    }
    assert_eq!(total, text.len() * 1000);
    black_box(total)
}

suite!(SIGNED_SHORT, SIGNED_LONG, SIGNED_WIDE, STRINGS);
