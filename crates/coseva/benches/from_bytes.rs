// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Signed conversion loops and UTF-8 conversion through the public trait.
//!
//! A clean `x86_64` Callgrind comparison measured signed short, long, and wide
//! loops at 488,034 / 879,034 / 535,031 instructions before tuning. The tuned
//! loops use 482,035 / 864,035 / 459,032 instructions. The 64-bit chunk loop
//! retains sign-aware accumulation because a final negation regressed it.
//! Delegating UTF-8 conversion through another wrapper regressed ASCII from
//! 357,433 to 369,433 instructions. Keeping the direct validation call restores
//! 357,433. Non-ASCII validation stays at 3,073,434 instructions.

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
