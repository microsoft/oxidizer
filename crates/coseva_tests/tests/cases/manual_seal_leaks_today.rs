// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A hand-written `StaticFormat` impl still compiles when it is consistent.
//!
//! Implementing `StaticFormat` by hand is unsupported, but it cannot be
//! prevented on stable Rust. The exported `csv_format!` macro expands in the
//! downstream crate and emits `impl $crate::format::sealed::Sealed for $name`,
//! so `sealed::Sealed` must be a `pub` item that any downstream crate can
//! name. Anything a downstream-expanded macro can name, hand-written code can
//! name too. A coseva-owned generic carrier, the only design that keeps every
//! `Sealed` impl inside coseva, would need a whole `FormatOptions` value as a
//! const-generic parameter, which needs the unstable `adt_const_params`
//! feature.
//!
//! What the constructors do guarantee is consistency: they reject, at compile
//! time, an unusable `FORMAT` or an `OPTIONS` other than `Some(FORMAT)`. The
//! compile-fail documentation tests pin those rejections. This test
//! shows that an impl matching what `csv_format!` generates is accepted, so
//! the check rejects only the inconsistent case.

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::format::{CsvFormat, StaticFormat};
use coseva::stream::adapters::SliceReader;

struct Rogue;

impl CsvFormat for Rogue {
    const OPTIONS: Option<FormatOptions> = Some(FormatOptions::CSV.delimiter(b'|'));
}

impl coseva::format::sealed::Sealed for Rogue {}

impl StaticFormat for Rogue {
    const FORMAT: FormatOptions = FormatOptions::CSV.delimiter(b'|');
}

#[test]
fn manual_seal_leaks_today() {
    let mut parser = SliceReader::<Rogue>::new(b"left|right\n", ParseOptions::new().headers(Headers::None)).expect("parser");
    let mut line = parser.next_line().expect("read").expect("record");
    assert_eq!(line.record().expect("record").get(1), Some(&b"right"[..]));
}
