// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(not(any(feature = "std", test)), no_std)]
#![forbid(unsafe_code)]
#![allow(
    clippy::unnecessary_safety_comment,
    reason = "clippy 1.95 takes the `// SAFETY:` line in the memory-map example of these docs for a comment on the first item, and later releases do not, so an `expect` would be unfulfilled on one of them"
)]

//! High-performance comma separated value reader/writer
//!
//! `coseva` reads and writes CSV and similar formats such as TSV, semicolon-separated exports, PostgreSQL `COPY`, and MySQL text dumps.
//! It also handles Excel files with CRLF (carriage return and line feed) and a UTF-8 BOM (byte order mark).
//! Fields return as borrowed slices of the input whenever the format allows it, so steady-state borrowed or reusable-record reading does not allocate.
//!
//! Read the
//! [performance report](https://github.com/microsoft/oxidizer/blob/main/crates/coseva/docs/PERF.md)
//! for reproducible instruction counts, memory measurements, parallel scaling, and comparisons with the `csv` crate.
//!
//! Start with the section that matches your task:
//!
//! - [Choosing a reader](#choosing-a-reader) explains in-memory, blocking I/O, push-driven, and parallel input.
//! - [Getting data out of a record](#getting-data-out-of-a-record) compares borrowed, reusable, owned, and typed rows.
//! - [Writing](#writing) covers byte sinks and typed encoding.
//! - [Formats](#formats) and [common input policies](#common-input-policies) cover dialects, headers, NULLs, whitespace, compatibility, and limits.
//! - [Reading less](#reading-less) covers filtering, projection, and indexes.
//! - [Errors and strictness](#errors-and-strictness) explains diagnostics and recovery.
//!
//! ```
//! use coseva::config::{FormatOptions, ParseOptions};
//! use coseva::stream::adapters::SliceReader;
//!
//! let mut reader = SliceReader::with_options(
//!     b"city,population\nBoston,650706\n",
//!     FormatOptions::CSV,
//!     ParseOptions::new(),
//! )?;
//!
//! // The first record is taken as headers by default.
//! assert_eq!(reader.header_index("population")?, Some(1));
//!
//! let mut line = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected one record"))?;
//! let record = line.record()?;
//! assert_eq!(record.get_str(0)?, Some("Boston"));
//! assert_eq!(record.parse::<u64>(1)?, Some(650_706));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Choosing a reader
//!
//! The streaming core lives in [`stream`], and ready-made adapters live in [`stream::adapters`].
//! The three readers differ only in which side drives the read loop.
//! Once you have a record, all three expose the same API, so switching readers changes only the constructor.
//!
//! | Reader | Who drives the loop | Use it when |
//! |---|---|---|
//! | [`stream::adapters::SliceReader`] | You do | The whole document is already one `&[u8]` (mapped, embedded, or read in full) |
//! | `stream::adapters::IoReader` *(requires `std`)* | You do, but it fetches | You have a file, socket, or any [`Read`] and want it to handle refills |
//! | [`stream::ByteReader`] | Something else does | An async runtime, an FFI callback, or a decompressor hands you blocks |
//!
//! [`stream::adapters::SliceReader`] is the fastest reader because it uses no intermediate buffer.
//! Every unescaped field borrows directly from the input slice with no copying or refilling.
//! Use it whenever the whole input fits in memory.
//! `stream::adapters::IoReader` *(requires `std`)* reads through a fixed-size window that refills as
//! you advance, so memory stays bounded regardless of file size.
//! A record that crosses a refill boundary copies into reader storage, so fields borrow from the reader rather than from your input.
//! Peak memory is the window plus the largest single record.
//!
//! [`stream::ByteReader`] is the sans-I/O (parsing without built-in input or output calls) core.
//! Instead of pulling from a [`Read`], you push each byte chunk with [`ByteReader::push`](stream::ByteReader::push) and drain [`stream::ReaderItems`] until `None`.
//! The reader holds only a partial trailing record until the next chunk arrives.
//! Records inside one chunk borrow directly from that chunk, so copying occurs only for records that cross chunk boundaries.
//! Use `ByteReader` for async sources or callbacks that you do not control, because neither fits a blocking [`Read`].
//! [`stream::adapters::SliceReader`] and [`stream::ByteReader`] work without `std`.
//! `stream::adapters::IoReader` needs `std` because [`Read`] requires it.
//!
//! For a file or other blocking reader, the loop is the same as for a slice.
//! Reuse an owned record when it must survive the next refill:
//!
//! ```
//! # #[cfg(feature = "std")] {
//! use std::io::Cursor;
//!
//! use coseva::ByteRecord;
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::IoReader;
//!
//! let input = Cursor::new(b"city,population\nBoston,650706\n".to_vec());
//! let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new())?;
//! let mut record = ByteRecord::new();
//! let mut populations = Vec::new();
//!
//! while reader.read_byte_record_into(&mut record)? {
//!     populations.push(record.parse::<u64>(1)?.ok_or("missing population field")?);
//! }
//! assert_eq!(populations, [650_706]);
//! # }
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! With `std`, `stream::adapters::IoReader::from_path` opens a path and owns the file, and `stream::adapters::IoReader::new` wraps any existing [`Read`].
//!
//! When a complete in-memory document is large enough for parsing itself to be
//! the bottleneck, the optional `parallel::ParallelParser` *(requires `parallel`)* can split it at
//! exact record boundaries.
//! Its borrowed `fold` and `for_each_record` paths suit reductions and independent work.
//! Ordered batch APIs return owned records.
//!
//! ## Driving a sans-I/O `ByteReader`
//!
//! Each [`ByteReader::push`](stream::ByteReader::push) returns a [`stream::ReaderItems`] operation that you must drain until `next_line` returns `Ok(None)` or an error.
//! Dropping it early cancels the reader with [`ErrorKind::Cancelled`].
//! After the producer reaches EOF (end of input), call [`ByteReader::finish`](stream::ByteReader::finish) and drain the final operation to emit any trailing unterminated record.
//! `finish` consumes the reader so later pushes fail to compile.
//!
//! ```
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::ByteReader;
//!
//! let mut reader = ByteReader::<Csv>::new(ParseOptions::new())?;
//! let mut cities = Vec::new();
//!
//! for bytes in [&b"city\nBos"[..], &b"ton\nSydney"[..]] {
//!     let mut items = reader.push(bytes)?;
//!     while let Some(mut line) = items.next_line()? {
//!         cities.push(
//!             line.record()?
//!                 .get_str(0)?
//!                 .ok_or("missing city field")?
//!                 .to_owned(),
//!         );
//!     }
//! }
//!
//! let mut tail = reader.finish()?;
//! while let Some(mut line) = tail.next_line()? {
//!     cities.push(
//!         line.record()?
//!             .get_str(0)?
//!             .ok_or("missing city field")?
//!             .to_owned(),
//!     );
//! }
//!
//! assert_eq!(cities, ["Boston", "Sydney"]);
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! [`next_line`]: stream::adapters::SliceReader::next_line
//! [`Read`]: https://doc.rust-lang.org/std/io/trait.Read.html
//!
//! # Getting data out of a record
//!
//! [`next_line`] finds only where the record ends and does not split fields.
//! You choose the record representation per record on [`Line`], so one loop can stay cheap for most rows and parse fully only when needed.
//! Everything in this section applies to all three readers.
//!
//! | From a `Line` | You get | Lifetime | Allocates |
//! |---|---|---|---|
//! | [`record`](Line::record) | A borrowed [`Record`] | Tied to the line | No, unless a field is escaped |
//! | [`read_byte_record_into`](Line::read_byte_record_into) | A reusable owned [`ByteRecord`] | Yours to keep | Only to grow the buffer |
//! | [`read_text_record_into`](Line::read_text_record_into) | A reusable owned [`TextRecord`] | Yours to keep | Only to grow the buffer |
//! | [`decoded`](Line::decoded) | Your own struct, via [`encoding::CsvDecode`] | Your choice | Only what your fields need |
//! | `Line::deserialized` *(requires `serde`)* | Your own type, via Serde | Your choice | Only what your fields need |
//!
//! ## Borrowed or owned
//!
//! [`Record`] is the zero-copy form and the fastest choice.
//! Unescaped fields point directly into the active input bytes (the caller's `&[u8]` for [`SliceReader`](stream::adapters::SliceReader), the reader's internal refill window for `IoReader`, or the current pushed chunk for [`ByteReader`](stream::ByteReader)), while fields that require unescaping or cross a chunk or refill boundary point into parser scratch storage.
//! Because a `Record` and every `&[u8]` or `&str` slice returned from it borrow the current [`Line`], those bytes stay usable only until you drop the line and advance or refill the parser.
//! Read what you need through [`get`](Record::get), [`get_str`](Record::get_str), or [`parse`](Record::parse), and copy fields or materialize an owned record when data must survive the next advance.
//! `get_str` tests UTF-8 only on the field you request, so reading text does not require a `TextRecord`.
//! [`FromBytes`] is the extension point for parsing custom field types.
//!
//! [`ByteRecord`] and [`TextRecord`] are the owned forms for records that must outlive the line.
//! Use them when collecting into a `Vec` or sending rows to another thread.
//! Both copy bytes, and both support reuse.
//! Declare one record outside the loop and fill it with [`read_byte_record_into`](Line::read_byte_record_into) on each iteration.
//! Once the buffer grows to fit, steady-state reading stops allocating.
//! Creating a fresh record on every iteration allocates on every row.
//!
//! The lending lifetime is enforced by the type system:
//!
//! ```compile_fail
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//!
//! let mut reader =
//!     SliceReader::<Csv>::new("a\n1\n2\n", ParseOptions::new()).unwrap();
//! let mut kept = Vec::new();
//! while let Some(mut line) = reader.next_line().unwrap() {
//!     kept.push(line.record().unwrap());
//! }
//! ```
//!
//! With `std`, an `IoReader` loop that always wants an owned record can call
//! `IoReader::read_byte_record_into` or `IoReader::read_text_record_into`
//! directly to combine advancement and parsing in one call.
//! [`ReaderItems::read_byte_record_into`](stream::ReaderItems::read_byte_record_into)
//! and [`ReaderItems::read_text_record_into`](stream::ReaderItems::read_text_record_into)
//! provide the same fused operation for a sans-I/O [`stream::ByteReader`] stream.
//! A `false` result finishes the current chunk until you push more bytes or call `finish`.
//!
//! The two owned types differ only in UTF-8 testing.
//! [`ByteRecord`] holds raw bytes without encoding rules, so it handles non-UTF-8 data and runs faster.
//! [`TextRecord`] tests UTF-8 once during parsing and returns `&str` on every access.
//! Use [`ByteRecord`] unless you need `&str`.
//!
//! Each record kind also has an iterator method ([`byte_records`], [`text_records`], [`decoded_records`], and `deserialized_records` *(requires `serde`)*) for whole-document loops.
//! Iterator items are owned because a Rust iterator cannot return values that borrow from itself.
//! Each owned-record iterator yields `Err(error)` once on the first failure and then stops (`None`) on subsequent calls.
//! Use a cursor loop over [`next_line`] when you want borrowed records.
//!
//! ## Typed rows
//!
//! Typed decoding is the usual destination. Derive [`CsvDecode`] *(requires the
//! `derive` feature)* and columns are matched by name when the document has
//! headers, positionally when it does not:
//!
//! ```
//! use coseva::config::ParseOptions;
//! # #[cfg(feature = "derive")] {
//! use coseva::encoding::CsvDecode;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//!
//! #[derive(CsvDecode)]
//! struct City<'row> {
//!     name: &'row str,
//!     population: u64,
//! }
//!
//! let mut reader =
//!     SliceReader::<Csv>::new(b"name,population\nBoston,650706\n", ParseOptions::new())?;
//! let mut line = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected one record"))?;
//! let city: City<'_> = line.decoded()?;
//!
//! assert_eq!(city.name, "Boston");
//! assert_eq!(city.population, 650_706);
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ### Customizing derived fields
//!
//! `CsvDecode` and `CsvEncode` bind named fields to headers. Their `#[csv]`
//! attributes handle schema differences without introducing a second record
//! type:
//!
//! | Attribute | Applies to | Purpose |
//! |---|---|---|
//! | `rename = "name"` | Both | Bind a field to a differently named column |
//! | `alias = "name"` | Decode | Accept an additional input spelling. Repeatable. |
//! | `default` | Decode | Use `Default::default()` for missing or empty input |
//! | `skip` | Both | Exclude the field from CSV |
//! | `parse_with = "path"` | Decode | Decode with an application function |
//! | `format_with = "path"` | Encode | Encode with an application function |
//!
//! Use `Option<T>` when absence must stay distinct from `T::default()`.
//! A custom parser receives the raw field bytes, so application types do not need a trait implementation in this crate.
//! `CsvEncode` rejects `alias` because an emitted column can have only one name.
//! An alias that repeats any field name or another alias causes a compile error.
//!
//! # Decoding versus Serde
//!
//! Both [`decoded`](Line::decoded) and `Line::deserialized` *(requires `serde`)*
//! turn a record into your own type, and both can borrow from the parser.
//! They differ in what stands between the bytes and your struct.
//!
//! [`CsvDecode`] is generated specifically for CSV and is the faster default.
//! Serde routes records through its format-independent data model, trading speed for compatibility with the Serde ecosystem.
//!
//! Use [`CsvDecode`] by default.
//! Choose Serde when you need features that native decoding does not provide.
//! Those include existing external types that derive `Deserialize`, `#[serde(...)]` attributes such as flattening, or types shared across multiple formats.
//!
//! ```
//! # #[cfg(feature = "serde")] {
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//! use serde::Deserialize;
//!
//! #[derive(Deserialize)]
//! struct Measurement {
//!     station: String,
//!     #[serde(rename = "temp_c")]
//!     celsius: f64,
//! }
//!
//! let input = "station,temp_c\nKBOS,21.5\nKSFO,17.25\n";
//! let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
//! let rows: Vec<Measurement> = reader
//!     .deserialized_records::<Measurement>()
//!     .collect::<Result<_, coseva::Error>>()?;
//! assert_eq!(rows[1].celsius, 17.25);
//! # }
//! # Ok::<(), coseva::Error>(())
//! ```
//!
//! In either path, prefer a borrowing struct with `&'row str` fields over an owning struct with `String` fields.
//! A borrowing struct points at bytes the parser already holds, so reading an unquoted text column does not allocate.
//! An owning struct copies every string into a new heap allocation.
//! Use owning types when the row must outlive the line, which the `_records` iterators also require, and use borrowing types everywhere else.
//!
//! When the whole document is wanted and the parser is not, [`decode_from_slice`],
//! `decode_from_reader` *(requires `std`)*, and `decode_from_path` *(requires `std`)* do it in one call, and
//! `serde::deserialize_from_slice`, `serde::deserialize_from_reader`, and
//! `serde::deserialize_from_path` *(all require `serde`, which implies `std`)* are their Serde counterparts. Each yields an
//! iterator of owned records that owns its reader, so unlike
//! [`decoded_records`](stream::adapters::SliceReader::decoded_records) it can be returned from
//! the expression that built it. They stream rather than collect, so only
//! [`decode_from_slice`] holds the document in memory, and only because the
//! caller already did.
//!
//! # Writing
//!
//! Writing mirrors reading. Pick the front end that matches where the bytes
//! need to go:
//!
//! | Writer | Use it when |
//! |---|---|
//! | `stream::adapters::IoWriter` *(requires `std`)* | Writing to a file or any [`Write`], with pooled chunk buffering and recoverable I/O errors |
//! | [`stream::adapters::BytesWriter`] | You want the finished document in memory as [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html), `Vec<u8>`, or `String` |
//! | [`stream::RecordWriter`] | Sans-I/O chunked encoding into caller-routed [`BytesView`](https://docs.rs/bytesbuf/latest/bytesbuf/struct.BytesView.html) chunks |
//!
//! When the values are already in hand, [`encode_to_vec`], `encode_to_writer` *(requires `std`)*, and
//! `encode_to_path` *(requires `std`)* do the whole document in one call, writing the header row from
//! the type. `encode_append_path` *(requires `std`)* resumes an existing document without repeating
//! its header, and `encode_to_segments` *(requires `std`)* rolls output across files at a `max_bytes`
//! rollover threshold (a single oversized record can exceed `max_bytes` rather than being split).
//! `encode_append_writer` and `encode_to_segments_with` *(both require `std`)* do the same over any
//! stream or writer rather than a file.
//! With the `serde` feature (which implies `std`), `serde::serialize_to_vec`, `serde::serialize_to_writer`,
//! and `serde::serialize_to_path` provide the corresponding Serde operations.
//! Deriving [`CsvEncode`](encoding::CsvEncode) as shown below requires the `derive` Cargo feature.
//!
//! ```
//! # #[cfg(feature = "derive")] {
//! use bytesbuf::mem::GlobalPool;
//! use coseva::config::EmitOptions;
//! use coseva::encoding::CsvEncode;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::BytesWriter;
//!
//! #[derive(CsvEncode)]
//! struct City {
//!     name: &'static str,
//!     population: u64,
//! }
//!
//! let memory = GlobalPool::new();
//! let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
//! writer.push_header::<City>()?;
//! writer.push_encoded(&City {
//!     name: "Washington, D.C.",
//!     population: 689_545,
//! })?;
//!
//! // Quoting happens only where the data requires it.
//! assert_eq!(
//!     writer.finish_vec()?,
//!     b"name,population\n\"Washington, D.C.\",689545\n",
//! );
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! A streaming writer can target a file, socket, or any other [`Write`].
//! Calling `finish` flushes remaining chunks and `into_inner` returns the
//! destination:
//!
//! ```
//! # #[cfg(feature = "std")] {
//! use bytesbuf::mem::GlobalPool;
//! use coseva::config::EmitOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::IoWriter;
//!
//! let memory = GlobalPool::new();
//! let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory)?;
//! writer.push(["city", "population"])?;
//! writer.finish()?;
//! let bytes = writer.into_inner().map_err(|_| "writer did not finish")?;
//! assert_eq!(bytes, b"city,population\n");
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//! With `std`, write directly to a file with `stream::adapters::IoWriter::create_path` for record-oriented
//! output or `encode_to_path` for typed values.
//!
//! ## Controlling output
//!
//! [`config::Quoting`] selects necessary, always, non-numeric, never, or raw quoting.
//! The dialect still controls delimiters, escapes, and record endings.
//! `IoWriter::finish` flushes remaining chunks before `IoWriter::into_inner` returns the sink.
//! That lets you observe and retry a destination write failure instead of losing buffered bytes on drop.
//!
//! ```
//! use bytesbuf::mem::GlobalPool;
//! use coseva::config::{EmitOptions, FormatOptions, Quoting};
//! use coseva::stream::adapters::BytesWriter;
//!
//! let memory = GlobalPool::new();
//! let format = FormatOptions::CSV.quoting(Quoting::Always);
//! let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
//! writer.push(["Boston", "650706"])?;
//! assert_eq!(writer.finish_vec()?, b"\"Boston\",\"650706\"\n");
//! # Ok::<(), coseva::Error>(())
//! ```
//!
//! ## Writing for spreadsheets
//!
//! The writer quotes and escapes fields as the format requires, but it does not change their content.
//! No format neutralizes a field that starts with `=`, `+`, `-`, `@`, a tab, or a carriage return, and that includes [`config::FormatOptions::EXCEL`].
//! A spreadsheet program such as Excel can evaluate such a field as a formula.
//! This attack is called CSV injection or formula injection.
//!
//! When you write untrusted text for spreadsheet users, neutralize the fields before emitting them.
//! A common mitigation puts a single quote (`'`) in front of each field that starts with one of these characters.
//! The prefix also changes legitimate values such as `-5`, so apply it only to free-text columns.
//!
//! ```
//! use std::borrow::Cow;
//!
//! use bytesbuf::mem::GlobalPool;
//! use coseva::config::{EmitOptions, FormatOptions};
//! use coseva::stream::adapters::BytesWriter;
//!
//! fn neutralize(field: &str) -> Cow<'_, str> {
//!     if field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
//!         Cow::Owned(format!("'{field}"))
//!     } else {
//!         Cow::Borrowed(field)
//!     }
//! }
//!
//! let memory = GlobalPool::new();
//! let mut writer = BytesWriter::with_options(FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
//! let row = ["Boston", "=SUM(A1:A9)"].map(neutralize);
//! writer.push(row.iter().map(|field| field.as_bytes()))?;
//! assert_eq!(writer.finish_vec()?, b"\xEF\xBB\xBFBoston,'=SUM(A1:A9)\r\n");
//! # Ok::<(), coseva::Error>(())
//! ```
//! [`Write`]: https://doc.rust-lang.org/std/io/trait.Write.html
//!
//! # Formats
//!
//! [`config::FormatOptions`] describes one CSV-shaped format, and the same value configures both readers and writers so a round trip names its format once.
//! Presets cover common formats such as [`CSV`](config::FormatOptions::CSV), [`TSV`](config::FormatOptions::TSV), [`SEMICOLON`](config::FormatOptions::SEMICOLON), [`EXCEL`](config::FormatOptions::EXCEL), [`POSTGRES_COPY_CSV`](config::FormatOptions::POSTGRES_COPY_CSV), and [`MYSQL`](config::FormatOptions::MYSQL).
//! Every setter is `const`, so you can declare a custom format once as a constant.
//!
//! Invocation-specific policy lives in [`config::ParseOptions`] and [`config::EmitOptions`].
//! Those types control header handling, field-count enforcement, resource limits, and buffer or chunk sizes.
//!
//! ```
//! use coseva::config::{FormatOptions, Headers, ParseOptions};
//! use coseva::stream::adapters::SliceReader;
//!
//! const HOUSE_FORMAT: FormatOptions = FormatOptions::TSV.comment(Some(b'#'));
//!
//! let mut reader = SliceReader::with_options(
//!     b"# a comment\nBoston\t650706\n",
//!     HOUSE_FORMAT,
//!     ParseOptions::new().headers(Headers::None),
//! )?;
//! let mut line = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected one record"))?;
//! assert_eq!(line.record()?.get_str(0)?, Some("Boston"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Naming the format at compile time
//!
//! Use [`with_options`](stream::adapters::SliceReader::with_options) when a format arrives at run time.
//! Common formats are recognized automatically and need no extra setup.
//! Use [`csv_format!`] when a custom format is fixed in source and used repeatedly.
//! That macro gives the format a type and tests it at compile time.
//!
//! ```
//! use coseva::config::{FormatOptions, Headers, ParseOptions};
//! use coseva::csv_format;
//! use coseva::stream::adapters::SliceReader;
//!
//! csv_format! {
//!     /// Our upstream system's pipe-delimited export.
//!     pub struct Upstream = FormatOptions::CSV.delimiter(b'|');
//! }
//!
//! let mut reader = SliceReader::<Upstream>::new(
//!     b"Boston|650706\n",
//!     ParseOptions::new().headers(Headers::None),
//! )?;
//! let mut line = reader
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected one record"))?;
//! assert_eq!(line.record()?.get_str(0)?, Some("Boston"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ### Choosing between `new` and `with_options`
//!
//! The two constructors differ in when the format is known, not in what they parse.
//! [`with_options`](stream::adapters::SliceReader::with_options) takes the format as a value, so it can come from a flag or configuration file.
//! [`new`](stream::adapters::SliceReader::new) takes the format as a type parameter, so it must be known at compile time.
//! Choose based on where the format comes from.
//!
//! Declaring a format with `csv_format!` also tests it at compile time.
//! An unusable combination, such as a delimiter equal to the quote byte, fails to compile instead of failing when you build a parser.
//! Each declared format adds specialized code, so reserve declarations for custom formats on hot paths.
//! See the `static_formats` example and the
//! [performance report](https://github.com/microsoft/oxidizer/blob/main/crates/coseva/docs/PERF.md).
//!
//! For peak release throughput, enable cross-crate inlining of internal SIMD
//! and storage kernels in your application's `Cargo.toml` release profile
//! (`lto = "thin"` and `codegen-units = 1`).
//!
//! ## Common input policies
//!
//! Format and parse configuration compose instead of selecting mutually exclusive modes:
//!
//! | Need | Configuration |
//! |---|---|
//! | Headerless input | [`config::Headers::None`] |
//! | Comments | [`config::FormatOptions::comment`] |
//! | Skip physical blank lines | [`config::FormatOptions::blank_records`] |
//! | Database NULL sentinels | [`config::FormatOptions::nulls`] |
//! | Surrounding whitespace | [`config::FormatOptions::trim`] |
//! | Deliberately permissive syntax | [`config::Syntax::Compatible`] |
//! | Per-record resource bounds | [`config::Limits`] |
//!
//! Headerless input must be selected explicitly.
//! Otherwise the reader consumes the first record as headers.
//! NULL is distinct from both an empty field and a missing field, and you can test it with [`Record::is_null`].
//!
//! ```
//! use coseva::config::{BlankRecords, FormatOptions, Headers, Nulls, ParseOptions, Whitespace};
//! use coseva::stream::adapters::SliceReader;
//!
//! let format = FormatOptions::CSV
//!     .comment(Some(b'#'))
//!     .blank_records(BlankRecords::Skip)
//!     .nulls(Nulls::Mysql)
//!     .trim(Whitespace::ALL);
//! let options = ParseOptions::new().headers(Headers::None);
//! let mut reader = SliceReader::with_options(b"# export\n\n Boston ,\\N\n", format, options)?;
//!
//! let mut line = reader.next_line()?.ok_or("expected a record")?;
//! let record = line.record()?;
//! assert_eq!(record.get_str(0)?, Some("Boston"));
//! assert_eq!(record.is_null(1), Some(true));
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! ### Working with headers
//!
//! [`stream::adapters::SliceReader::headers`] returns the active header record.
//! [`stream::adapters::SliceReader::header_index`] resolves the first matching column, while
//! [`stream::adapters::SliceReader::header_indices`] returns every position when names are
//! duplicated. Filters, typed decoding, projections, and Serde maps never pick
//! one of several columns sharing a name: they report the name as ambiguous.
//! [`stream::adapters::SliceReader::set_headers`] supplies application-defined headers without
//! consuming them from the document. The I/O and sans-I/O readers provide the
//! same operations.
//!
//! [Errors and strictness](#errors-and-strictness) explains compatibility configuration, recovery, and resource limits.
//!
//! For a file larger than memory, use `IoReader` for bounded buffered I/O or pass a safely managed memory map to `SliceReader`.
//! Mapped fields borrow directly from mapped pages, and the caller must uphold the file-lifetime safety contract of the mapping library.
//!
//! ```
//! use std::io::Write;
//!
//! use coseva::config::{FormatOptions, ParseOptions};
//! use coseva::stream::adapters::SliceReader;
//!
//! let mut file = tempfile::NamedTempFile::new()?;
//! file.write_all(b"city,population\nBoston,650706\nSydney,5231150\n")?;
//! file.flush()?;
//!
//! // SAFETY: this test owns the file and does not mutate or truncate it while
//! // the mapping exists.
//! let mapped = unsafe { memmap2::Mmap::map(file.as_file())? };
//! let mut reader = SliceReader::with_options(&*mapped, FormatOptions::CSV, ParseOptions::new())?;
//!
//! let mut total = 0_u64;
//! while let Some(mut line) = reader.next_line()? {
//!     total += line
//!         .record()?
//!         .parse::<u64>(1)?
//!         .ok_or("missing population field")?;
//! }
//! assert_eq!(total, 5_881_856);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Reading less
//!
//! The fastest way to parse a field is to never parse it. Most CSV work reads
//! a document far larger than the answer it wants, and coseva gives you three
//! ways to say so up front.
//!
//! ## Skip records you do not want
//!
//! A [`Predicate`] runs inside the reader rather than after parsing.
//! [`next_matching_line`](stream::adapters::SliceReader::next_matching_line) matches the logical parsed value of one column (after unescaping and configured whitespace trimming, with NULL fields never matching).
//! A conservative raw-byte pre-filter skips obvious non-matches before full field parsing, falling back to full parsing whenever quotes, escapes, or trimming could change the result so only matching rows reach your loop.
//!
//! The gain scales with how many records you reject.
//! Filtering in application code parses every record before testing it, while pushdown skips that work for rejected records.
//! Pushdown adds a small cost when almost every record matches, so use it when you expect to reject a large share of the input.
//! Predicates accept a column index or a header name and support equality, containment, prefix, and suffix matching through [`MatchKind`].
//!
//! ```
//! use coseva::Predicate;
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//!
//! let input = "city,country\nBoston,US\nSydney,AU\nDallas,US\n";
//! let predicate = Predicate::equals("country", "US");
//! let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
//! let mut cities = Vec::new();
//!
//! while let Some(mut line) = reader.next_matching_line(&predicate)? {
//!     cities.push(
//!         line.record()?
//!             .get_str(0)?
//!             .ok_or("missing city field")?
//!             .to_owned(),
//!     );
//! }
//! assert_eq!(cities, ["Boston", "Dallas"]);
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! ## Read only the columns you want
//!
//! Name only the columns you actually need on your decoded or deserialized
//! struct. Columns you do not name skip typed conversion, while parsing and any
//! required unescaping still materialize the full CSV record.
//!
//! When you choose columns at run time instead of in a struct definition, [`FieldProjection`] resolves them once.
//! [`Record::project`] then returns one `Option<&[u8]>` per selected position in the requested order, yielding `None` when a short record omits a column instead of shifting later fields.
//!
//! ```
//! use coseva::FieldProjection;
//! use coseva::config::ParseOptions;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//!
//! let input = "city,country,population\nBoston,US,650706\n";
//! let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
//! let headers = reader.headers()?.ok_or("expected headers")?.clone();
//! let projection = FieldProjection::from_headers(&headers, ["population", "city"])?;
//!
//! let mut line = reader.next_line()?.ok_or("expected a record")?;
//! let record = line.record()?;
//! let selected: Vec<Option<&[u8]>> = record.project(&projection).collect();
//! assert_eq!(selected, [Some(&b"650706"[..]), Some(&b"Boston"[..])]);
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! ## Skip straight to a record
//!
//! With the `index` feature (which implies `std`), `index::CsvIndex` builds a record-offset index
//! once and then seeks directly to any record, instead of rescanning the
//! document to reach it. Worth it when you will read the same file many times,
//! or need random access rather than a pass.
//!
//! ```
//! # #[cfg(feature = "index")] {
//! use coseva::index::{CsvIndex, IndexOptions};
//!
//! let source = "city,population\nBoston,650706\nSydney,5312163\nDallas,1304379\n";
//! let index = CsvIndex::build(source, IndexOptions::default())?;
//! let mut parser = index.parser_at(source, 2)?;
//! let mut line = parser.next_line()?.ok_or("expected an indexed record")?;
//! assert_eq!(line.record()?.get_str(0)?, Some("Sydney"));
//! # }
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! For persistent indexes, build in memory with
//! `index::CsvIndex::build_path` and use `index::CsvIndex::save` and
//! `index::CsvIndex::load`. `index::create_path` writes an index
//! directly, and `index::CsvIndexReader` keeps lookup on disk when the index
//! itself is too large to retain in memory.
//!
//! # Errors and strictness
//!
//! Parsing is strict by default.
//! Quotes inside unquoted fields, bytes after a closing quote, invalid escapes, and unterminated quoted fields all return errors.
//! Every [`Error`] carries a [`Location`]; when [`Location::is_known`] is true, it reports byte offset, line, record, and field in the CSV source.
//! A syntax error fails that reader for the rest of the current stream because later offsets are no longer reliable.
//!
//! You can accept non-standard input selectively through [`config::Syntax::Compatible`] and an explicit [`config::Recovery`] policy.
//! Resource limits ([`config::Limits`]) run during scanning before a hostile document can trigger a large allocation.
//!
//! To restart from a known-good state, use [`stream::adapters::SliceReader::seek`],
//! `stream::adapters::IoReader::seek` or `stream::adapters::IoReader::rewind` *(require `std`)* for seekable input, or
//! [`stream::ByteReader::reset`] before starting a new pushed stream.
//!
//! Conversion through [`Line::decoded`] keeps the full location from the reader and includes any derived field name.
//! Converting an isolated field with [`Record::parse`] reports its field index but has no document context.
//! Deriving [`CsvDecode`] as shown below requires the `derive` Cargo feature.
//!
//! ```
//! # #[cfg(feature = "derive")] {
//! use coseva::config::ParseOptions;
//! use coseva::encoding::CsvDecode;
//! use coseva::format::Csv;
//! use coseva::stream::adapters::SliceReader;
//!
//! #[derive(Debug, CsvDecode)]
//! struct Row {
//!     population: u64,
//! }
//!
//! let mut reader = SliceReader::<Csv>::new("population\nnot-a-number\n", ParseOptions::new())?;
//! let mut line = reader.next_line()?.ok_or("expected a record")?;
//! let error = line.decoded::<Row>().expect_err("invalid number");
//! assert_eq!(error.location().record, 1);
//! assert_eq!(error.field_name(), Some("population"));
//! # }
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```
//!
//! # Feature flags
//!
//! | Feature | Default | Adds |
//! |---|---|---|
//! | `std` | yes | `stream::adapters::IoReader`, `stream::adapters::IoWriter`, filesystem helpers, seeking |
//! | `derive` | no | `#[derive(CsvDecode)]` and `#[derive(CsvEncode)]` |
//! | `serde` | no | Serde deserialization and serialization (implies `std`) |
//! | `index` | no | `index::CsvIndex` random access (implies `std`) |
//! | `parallel` | no | Parallel whole-slice processing (implies `std`) |
//! | `multibyte` | no | Multi-byte delimiters and record terminators |
//! | `compact_str` | no | `CompactString` field conversion |
//!
//! The `compact_str` feature implements [`FromBytes`], [`DecodeField`](encoding::DecodeField), and [`EncodeField`](encoding::EncodeField) for `compact_str::CompactString`.
//! That type becomes part of the public API of this crate while the feature is enabled.
//! `compact_str` is still below 1.0, so upgrading to its next breaking release is a breaking change for callers who enable this feature.
//!
//! With default features disabled, the crate runs in `no_std` with `alloc`.
//! The target must support pointer-width atomics (indivisible operations on pointer-sized values).
//! [`stream::ByteReader`], [`stream::RecordWriter`], [`stream::adapters::SliceReader`], [`stream::adapters::BytesWriter`], records, typed decoding and encoding, and field projection all stay available in this baseline `no_std` configuration.
//! Buffered I/O, filesystem access, and optional features marked as requiring `std` in the feature table above (such as `index`, `serde`, and `parallel`) require `std`.
//!
//! ```toml
//! coseva = { version = "0.1", default-features = false }
//! ```
//!
//! # Examples
//!
//! The `examples/` directory holds a runnable program per topic:
//! `quickstart`, `io`, `typed_decode`, `writing`, `dialects`,
//! `static_formats`, `filtering`, `projection`, `indexed`, `errors`,
//! `serde_roundtrip`, `split_and_append`, and `push`.
//!
//! [`CsvDecode`]: encoding::CsvDecode
//! [`byte_records`]: stream::adapters::SliceReader::byte_records
//! [`text_records`]: stream::adapters::SliceReader::text_records
//! [`decoded_records`]: stream::adapters::SliceReader::decoded_records

extern crate alloc;

#[cfg(test)]
extern crate self as coseva;

pub mod config;
pub mod encoding;
pub mod format;
pub mod iter;
pub mod stream;

mod byte_record;
mod consume;
mod emit;
mod engine;
mod error;
mod field_ends;
mod field_projection;
mod field_value;
mod filter;
mod from_bytes;
mod generate;
mod line;
mod reclaim;
mod record;
mod search;
mod span;
mod text_record;

#[doc(inline)]
pub use byte_record::ByteRecord;
#[doc(inline)]
pub use consume::decode_from_slice;
#[cfg(any(test, feature = "std"))]
#[doc(inline)]
pub use consume::{decode_from_path, decode_from_reader};
#[doc(inline)]
pub use error::{Error, ErrorKind, Location, Result};
#[doc(inline)]
pub use field_projection::FieldProjection;
#[doc(inline)]
pub use filter::{Column, MatchKind, Predicate};
#[doc(inline)]
pub use from_bytes::{FromBytes, FromBytesError};
#[doc(inline)]
pub use generate::encode_to_vec;
#[cfg(any(test, feature = "std"))]
#[doc(inline)]
pub use generate::{
    encode_append_path, encode_append_writer, encode_to_path, encode_to_segments, encode_to_segments_with, encode_to_writer,
};
#[doc(inline)]
pub use line::Line;
#[doc(inline)]
pub use record::Record;
#[doc(inline)]
pub use text_record::TextRecord;

#[cfg(any(test, feature = "index"))]
pub mod index;

#[cfg(any(test, feature = "parallel"))]
pub mod parallel;

#[cfg(any(test, feature = "serde"))]
pub mod serde;

#[cfg(any(test, feature = "benchmarking"))]
#[doc(hidden)]
pub mod benchmark;

#[cfg(doctest)]
mod compiler_contracts;
