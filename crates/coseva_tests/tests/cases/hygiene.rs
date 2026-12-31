// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The derive must expand hygienically: a downstream module that shadows the
//! standard names it relies on, and even declares local modules that collide
//! with the crate roots it references, must not change what it generates. The
//! derive names everything through absolute `::core` and `::coseva` paths, so
//! none of the hostile items below can reach its expansion.

use ::coseva::encoding::{CsvDecode, CsvEncode};

// Shadow the prelude names the generated code would otherwise pick up.
type Result = ();
type Option = ();
struct Ok;
struct Some;
struct None;
struct Err;
trait Default {}
trait AsRef {}
struct Sized;
#[expect(non_camel_case_types, reason = "shadow the primitive name")]
struct u8;
#[expect(non_camel_case_types, reason = "shadow the primitive name")]
struct usize;
#[expect(non_camel_case_types, reason = "shadow the primitive name")]
struct str;

// Local modules whose names collide with the crate roots the derive names.
// Absolute paths ignore them, so expansion is unaffected.
mod core {}
mod std {}
mod coseva {}

#[derive(CsvDecode, CsvEncode)]
struct Row {
    #[csv(parse_with = "record")]
    a: u32,
    b: String,
}

#[derive(CsvDecode, CsvEncode)]
#[csv(rename_all = "camelCase")]
struct Borrowed<'a, __R: ::core::default::Default, __V: ::core::default::Default> {
    #[csv(rename = "label")]
    label_text: &'a ::core::primitive::str,
    #[csv(parse_with = "record", format_with = "format_record")]
    count: u32,
    #[csv(default)]
    fallback: u32,
    #[csv(skip)]
    skipped_record: __R,
    #[csv(skip)]
    skipped_visitor: __V,
}

#[derive(CsvDecode)]
struct Aliased<'a> {
    #[csv(alias = "old", alias = "older")]
    value: &'a ::core::primitive::str,
}

#[derive(CsvDecode, CsvEncode)]
struct Tuple<'a>(#[csv(rename = "label")] &'a ::core::primitive::str, #[csv(skip)] u32);

#[expect(clippy::trivially_copy_pass_by_ref, reason = "custom CSV formatters receive borrowed fields")]
fn format_record(value: &u32) -> ::std::string::String {
    value.to_string()
}

fn record(bytes: &[::core::primitive::u8]) -> ::core::result::Result<u32, ::coseva::FromBytesError> {
    <u32 as ::coseva::FromBytes>::from_bytes(bytes)
}

#[test]
fn hygiene() {
    assert_eq!(<Row as CsvDecode>::field_names(), &["a", "b"]);
    assert_eq!(<Row as CsvEncode>::field_names(), &["a", "b"]);
    assert_eq!(
        <Borrowed<'_, u32, bool> as CsvEncode>::field_names(),
        &["label", "count", "fallback"]
    );
    assert_eq!(<Aliased<'_> as CsvDecode>::field_names(), &["value"]);
    assert_eq!(<Tuple<'_> as CsvEncode>::field_names(), &["label"]);
    let mut visitor = ::coseva::encoding::CollectVisitor::new();
    let record = ::coseva::ByteRecord::from_iter(["text", "42", "7"]);
    let row = record.decode::<Borrowed<'_, u32, bool>>().unwrap();
    assert_eq!((row.skipped_record, row.skipped_visitor), (0, false));
    row.csv_encode(&mut visitor).unwrap();
    assert_eq!(visitor.fields(), &[b"text".to_vec(), b"42".to_vec(), b"7".to_vec()]);
}
