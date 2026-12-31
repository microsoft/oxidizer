// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compiler-owned type and constant-evaluation contracts complement the macro expansion snapshots.
//!
//! A declaration rejects a delimiter that is also the quote byte.
//!
//! ```compile_fail,E0080
//! use coseva::config::FormatOptions;
//! coseva::csv_format! {
//!     pub struct Broken = FormatOptions::CSV.delimiter(b'"');
//! }
//! ```
//!
//! A constructor rejects a manual format whose options disagree with its format.
//!
//! ```compile_fail,E0080
//! use coseva::config::{FormatOptions, ParseOptions};
//! use coseva::format::{CsvFormat, StaticFormat};
//! use coseva::stream::adapters::SliceReader;
//! struct Rogue;
//! impl CsvFormat for Rogue {
//!     const OPTIONS: Option<FormatOptions> = Some(FormatOptions::CSV);
//! }
//! impl coseva::format::sealed::Sealed for Rogue {}
//! impl StaticFormat for Rogue {
//!     const FORMAT: FormatOptions = FormatOptions::TSV;
//! }
//! fn main() {
//!     let _parser = SliceReader::<Rogue>::new(b"a,b\n", ParseOptions::new());
//! }
//! ```
//!
//! `Line` is intentionally not `UnwindSafe` because it mutably borrows parser state.
//!
//! ```compile_fail,E0277
//! fn assert_unwind_safe<T: core::panic::UnwindSafe>() {}
//! assert_unwind_safe::<coseva::Line<'static>>();
//! ```
//!
//! A borrowed record iterator is intentionally not `UnwindSafe` while it mutably
//! borrows its parser.
//!
//! ```compile_fail,E0277
//! use coseva::iter::ByteRecords;
//! use coseva::stream::adapters::SliceReader;
//! fn assert_unwind_safe<T: core::panic::UnwindSafe>() {}
//! assert_unwind_safe::<ByteRecords<'static, SliceReader<'static>>>();
//! ```

#[cfg(feature = "std")]
mod std_contracts {
    //! Constructor contracts that require `std`-backed fixtures.
    //!
    //! A constructor also rejects unusable options in a manual format.
    //!
    //! ```compile_fail,E0080
    //! use coseva::config::{EmitOptions, FormatOptions};
    //! use coseva::format::{CsvFormat, StaticFormat};
    //! use coseva::stream::adapters::BytesWriter;
    //! struct Rogue;
    //! impl CsvFormat for Rogue {
    //!     const OPTIONS: Option<FormatOptions> = Some(FormatOptions::CSV.delimiter(b'"'));
    //! }
    //! impl coseva::format::sealed::Sealed for Rogue {}
    //! impl StaticFormat for Rogue {
    //!     const FORMAT: FormatOptions = FormatOptions::CSV.delimiter(b'"');
    //! }
    //! fn main() {
    //!     let memory = bytesbuf::mem::GlobalPool::new();
    //!     let _writer = BytesWriter::<Rogue>::new(EmitOptions::new(), &memory);
    //! }
    //! ```
}

#[cfg(feature = "derive")]
mod derive_contracts {
    //! Derive-macro type contracts that require the `derive` feature.
    //!
    //! A custom formatter must return bytes or a type that implements `AsRef<[u8]>`.
    //!
    //! ```compile_fail,E0277
    //! use coseva::encoding::CsvEncode;
    //! fn formats_to_int(_value: &u32) -> u32 { 0 }
    //! #[derive(CsvEncode)]
    //! struct Row {
    //!     #[csv(format_with = "formats_to_int")]
    //!     value: u32,
    //! }
    //! ```
    //!
    //! An unconstrained generic field cannot be decoded.
    //!
    //! ```compile_fail,E0277
    //! use coseva::encoding::CsvDecode;
    //! #[derive(CsvDecode)]
    //! struct Row<T> { value: T }
    //! ```
    //!
    //! An unconstrained generic field cannot be encoded.
    //!
    //! ```compile_fail,E0277
    //! use coseva::encoding::CsvEncode;
    //! #[derive(CsvEncode)]
    //! struct Row<T> { value: T }
    //! ```
    //!
    //! A concrete field must implement the decoding trait.
    //!
    //! ```compile_fail,E0277
    //! use coseva::encoding::CsvDecode;
    //! struct NotDecodable;
    //! #[derive(CsvDecode)]
    //! struct Row { value: NotDecodable }
    //! ```
    //!
    //! A concrete field must implement the encoding trait.
    //!
    //! ```compile_fail,E0277
    //! use coseva::encoding::CsvEncode;
    //! struct NotEncodable;
    //! #[derive(CsvEncode)]
    //! struct Row { value: NotEncodable }
    //! ```
    //!
    //! A custom parser must accept a byte slice.
    //!
    //! ```compile_fail,E0308
    //! use coseva::encoding::CsvDecode;
    //! fn parses_an_int(_value: u32) -> Result<u32, core::convert::Infallible> {
    //!     Ok(0)
    //! }
    //! #[derive(CsvDecode)]
    //! struct Row {
    //!     #[csv(parse_with = "parses_an_int")]
    //!     value: u32,
    //! }
    //! ```
}
