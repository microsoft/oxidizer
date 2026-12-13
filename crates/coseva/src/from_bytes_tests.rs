// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::*;

#[test]
fn clinger_paths_accept_signed_decimals_and_both_exponent_spellings() {
    for sign in ["", "+", "-"] {
        for significand in ["0", "1", "9", "19", ".5", "1.", "12.5", "0.009", "16777209"] {
            for exponent in ["", "e0", "E0", "e+1", "E-1", "e9", "E-9", "e10", "E-10"] {
                let input = format!("{sign}{significand}{exponent}");
                let expected64: f64 = input.parse().expect("valid decimal");
                let expected32: f32 = input.parse().expect("valid decimal");
                assert_eq!(
                    parse_f64_fast(input.as_bytes()).map(f64::to_bits),
                    Some(expected64.to_bits()),
                    "{input}"
                );
                // Fractional digits contribute to the power-of-ten bound too.
                let fractional = significand.split_once('.').map_or(0, |(_, fraction)| fraction.len());
                let explicit = exponent.get(1..).map_or(0, |digits| digits.parse::<i32>().expect("exponent"));
                let scale = explicit - i32::try_from(fractional).expect("short fraction");
                if (-10..=10).contains(&scale) {
                    assert_eq!(
                        parse_f32_fast(input.as_bytes()).map(f32::to_bits),
                        Some(expected32.to_bits()),
                        "{input}"
                    );
                } else {
                    assert_eq!(parse_f32_fast(input.as_bytes()), None, "{input}");
                }
            }
        }
    }
}

#[test]
fn clinger_paths_distinguish_fast_path_boundaries_from_valid_fallbacks() {
    for input in [
        "9007199254740989",
        "900719925474098.0",
        "1e22",
        "1e-22",
        "1E+22",
        "00000000000000000000000000000001",
    ] {
        let expected: f64 = input.parse().expect("valid decimal");
        assert_eq!(
            parse_f64_fast(input.as_bytes()).map(f64::to_bits),
            Some(expected.to_bits()),
            "{input}"
        );
    }
    for input in [
        "9007199254740990",
        "9007199254740999",
        "900719925474099.0",
        "900719925474098.10",
        "1e23",
        "1e-23",
        "1e100",
        "1e999",
        "1e0000000000000000000000000000001",
        "000000000000000000000000000000001",
    ] {
        assert_eq!(parse_f64_fast(input.as_bytes()), None, "{input}");
        let expected: f64 = input.parse().expect("valid fallback");
        assert_eq!(
            parse_f64(input.as_bytes()).expect("fallback").to_bits(),
            expected.to_bits(),
            "{input}"
        );
    }
    for input in ["16777209", "1677720.0", "1e10", "1e-10", "000000000000000000000001"] {
        let expected: f32 = input.parse().expect("valid decimal");
        assert_eq!(
            parse_f32_fast(input.as_bytes()).map(f32::to_bits),
            Some(expected.to_bits()),
            "{input}"
        );
    }
    for input in [
        "16777210",
        "16777219",
        "1677721.0",
        "1677720.90",
        "1e11",
        "1e-11",
        "1e99",
        "1e100",
        "1e101",
        "1e999",
        "0000000000000000000000001",
    ] {
        assert_eq!(parse_f32_fast(input.as_bytes()), None, "{input}");
        let expected: f32 = input.parse().expect("valid fallback");
        assert_eq!(
            parse_f32(input.as_bytes()).expect("fallback").to_bits(),
            expected.to_bits(),
            "{input}"
        );
    }
}

#[test]
fn clinger_paths_never_accept_partial_or_malformed_numbers() {
    for input in [
        "",
        "+",
        "-",
        ".",
        "+.",
        "-.",
        "e1",
        ".e1",
        "1e",
        "1e+",
        "1e-",
        "1e1x",
        "1x",
        "1.2x",
        "1.:",
        "1.2:",
        "1..2",
        "1e1.2",
        "1e:0",
        "1e:",
        "1e0:",
        "1:",
        ":1",
        " 1",
        "1 ",
        "NaN",
        "inf",
        "-inf",
        "1e00000000000000000000000000000000",
    ] {
        assert_eq!(parse_f64_fast(input.as_bytes()), None, "{input}");
        assert_eq!(parse_f32_fast(input.as_bytes()), None, "{input}");
    }
    for input in [b"".as_slice(), b"x", b"1e", b"1\xff", b"1e\xff"] {
        let expected = if input.is_empty() {
            ErrorKind::EmptyField
        } else {
            ErrorKind::InvalidValue
        };
        assert_eq!(parse_f64_slow(input), Err(expected));
        assert_eq!(parse_f32_slow(input), Err(expected));
    }
}

#[test]
fn ordinary_float_conversions_avoid_the_general_parser_but_outliers_use_it() {
    for input in ["0", "-12.5", "+.5", "1.25e2", "1E-2"] {
        FLOAT_FALLBACKS.with(|count| count.set(0));
        let expected64: f64 = input.parse().unwrap();
        let expected32: f32 = input.parse().unwrap();
        assert_eq!(parse_f64(input.as_bytes()).unwrap().to_bits(), expected64.to_bits());
        assert_eq!(parse_f32(input.as_bytes()).unwrap().to_bits(), expected32.to_bits());
        assert_eq!(FLOAT_FALLBACKS.with(core::cell::Cell::get), 0, "{input}");
    }
    for input in ["1e100", "NaN", "1.2345678901234567890123456789012345"] {
        FLOAT_FALLBACKS.with(|count| count.set(0));
        let expected64: f64 = input.parse().unwrap();
        let expected32: f32 = input.parse().unwrap();
        assert_eq!(parse_f64(input.as_bytes()).unwrap().to_bits(), expected64.to_bits());
        assert_eq!(parse_f32(input.as_bytes()).unwrap().to_bits(), expected32.to_bits());
        assert_eq!(FLOAT_FALLBACKS.with(core::cell::Cell::get), 2, "{input}");
    }
}

#[test]
fn digit_reductions_reject_each_invalid_lane_and_preserve_digit_order() {
    for digit in 0..=9 {
        assert_eq!(<u8 as DigitFromU8>::from_digit(digit), digit);
        assert_eq!(<i8 as DigitFromU8>::from_digit(digit), i8::try_from(digit).expect("decimal digit"));
    }
    assert_eq!(four_digits(*b"1937"), Some(1937));
    assert_eq!(eight_digits(*b"19372508"), Some(19_372_508));
    for invalid in [0, b'/', b':', b'x', 0x80, 0xff] {
        for index in 0..8 {
            let mut chunk = *b"19372508";
            chunk[index] = invalid;
            assert_eq!(eight_digits(chunk), None);
            if index < 4 {
                assert_eq!(four_digits(chunk[..4].try_into().expect("four bytes")), None);
            }
        }
    }
}
