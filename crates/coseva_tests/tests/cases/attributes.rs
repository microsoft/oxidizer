// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile-time and header-name smoke test for the derive's core field-shaping
//! attributes (`rename_all`, `rename`, `default`, `parse_with`, `format_with`,
//! and `skip`). Additional attribute forms such as `alias` are covered in
//! `decode_alias.rs`.

use std::str::{Utf8Error, from_utf8};

use coseva::encoding::{CsvDecode, CsvEncode};

fn parse_flag(raw: &[u8]) -> Result<bool, Utf8Error> {
    Ok(from_utf8(raw)?.trim() == "yes")
}

#[expect(clippy::trivially_copy_pass_by_ref, reason = "custom CSV formatters receive borrowed fields")]
fn format_flag(flag: &bool) -> &'static str {
    if *flag { "yes" } else { "no" }
}

#[derive(CsvDecode, CsvEncode)]
#[csv(rename_all = "PascalCase")]
struct Row {
    // `rename` overrides the container rule.
    #[csv(rename = "City")]
    city_name: String,
    // The container rule supplies this header.
    population: u64,
    // `default` fills the column when it is absent or empty.
    #[csv(default)]
    elevation: i32,
    // Custom decode and encode hooks on one field.
    #[csv(parse_with = "parse_flag", format_with = "format_flag")]
    capital: bool,
    // Excluded from CSV in both directions.
    #[csv(skip)]
    internal: usize,
}

#[test]
fn attributes() {
    assert_eq!(<Row as CsvDecode>::field_names(), &["City", "Population", "Elevation", "Capital"]);
    assert_eq!(<Row as CsvEncode>::field_names(), &["City", "Population", "Elevation", "Capital"]);
}
