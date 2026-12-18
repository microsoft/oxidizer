<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Coseva Logo" width="96">

# Coseva

[![crate.io](https://img.shields.io/crates/v/coseva.svg)](https://crates.io/crates/coseva)
[![docs.rs](https://docs.rs/coseva/badge.svg)](https://docs.rs/coseva)
[![MSRV](https://img.shields.io/crates/msrv/coseva)](https://crates.io/crates/coseva)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

High-performance comma separated value reader/writer

`coseva` reads and writes CSV and similar formats such as TSV, semicolon-separated exports, PostgreSQL `COPY`, and MySQL text dumps.
It also handles Excel files with CRLF (carriage return and line feed) and a UTF-8 BOM (byte order mark).
Fields return as borrowed slices of the input whenever the format allows it, so steady-state borrowed or reusable-record reading does not allocate.

Read the
[performance report][__link0]
for reproducible instruction counts, memory measurements, parallel scaling, and comparisons with the `csv` crate.

Start with the section that matches your task:

* [Choosing a reader](#choosing-a-reader) explains in-memory, blocking I/O, push-driven, and parallel input.
* [Getting data out of a record](#getting-data-out-of-a-record) compares borrowed, reusable, owned, and typed rows.
* [Writing](#writing) covers byte sinks and typed encoding.
* [Formats](#formats) and [common input policies](#common-input-policies) cover dialects, headers, NULLs, whitespace, compatibility, and limits.
* [Reading less](#reading-less) covers filtering, projection, and indexes.
* [Errors and strictness](#errors-and-strictness) explains diagnostics and recovery.

```rust
use coseva::config::{FormatOptions, ParseOptions};
use coseva::stream::adapters::SliceReader;

let mut reader = SliceReader::with_options(
    b"city,population\nBoston,650706\n",
    FormatOptions::CSV,
    ParseOptions::new(),
)?;

// The first record is taken as headers by default.
assert_eq!(reader.header_index("population")?, Some(1));

let mut line = reader
    .next_line()?
    .ok_or_else(|| std::io::Error::other("expected one record"))?;
let record = line.record()?;
assert_eq!(record.get_str(0)?, Some("Boston"));
assert_eq!(record.parse::<u64>(1)?, Some(650_706));
```

## Choosing a reader

The streaming core lives in [`stream`][__link1], and ready-made adapters live in [`stream::adapters`][__link2].
The three readers differ only in which side drives the read loop.
Once you have a record, all three expose the same API, so switching readers changes only the constructor.

|Reader|Who drives the loop|Use it when|
|------|-------------------|-----------|
|[`stream::adapters::SliceReader`][__link3]|You do|The whole document is already one `&[u8]` (mapped, embedded, or read in full)|
|[`stream::ByteReader`][__link4]|Something else does|An async runtime, an FFI callback, or a decompressor hands you blocks|

[`stream::adapters::SliceReader`][__link5] is the fastest reader because it uses no intermediate buffer.
Every unescaped field borrows directly from the input slice with no copying or refilling.
Use it whenever the whole input fits in memory.
you advance, so memory stays bounded regardless of file size.
A record that crosses a refill boundary copies into reader storage, so fields borrow from the reader rather than from your input.
Peak memory is the window plus the largest single record.

[`stream::ByteReader`][__link6] is the sans-I/O (parsing without built-in input or output calls) core.
Instead of pulling from a [`Read`][__link7], you push each byte chunk with [`ByteReader::push`][__link8] and drain [`stream::ReaderItems`][__link9] until `None`.
The reader holds only a partial trailing record until the next chunk arrives.
Records inside one chunk borrow directly from that chunk, so copying occurs only for records that cross chunk boundaries.
Use `ByteReader` for async sources or callbacks that you do not control, because neither fits a blocking [`Read`][__link10].
needs `std` because [`Read`][__link11] requires it.

For a file or other blocking reader, the loop is the same as for a slice.
Reuse an owned record when it must survive the next refill:

```rust
use std::io::Cursor;

use coseva::ByteRecord;
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::IoReader;

let input = Cursor::new(b"city,population\nBoston,650706\n".to_vec());
let mut reader = IoReader::<_, Csv>::new(input, ParseOptions::new())?;
let mut record = ByteRecord::new();
let mut populations = Vec::new();

while reader.read_byte_record_into(&mut record)? {
    populations.push(record.parse::<u64>(1)?.unwrap_or_default());
}
assert_eq!(populations, [650_706]);
```

When a complete in-memory document is large enough for parsing itself to be
exact record boundaries.
Its borrowed `fold` and `for_each_record` paths suit reductions and independent work.
Ordered batch APIs return owned records.

### Driving a sans-I/O `ByteReader`

Each [`ByteReader::push`][__link12] returns a [`stream::ReaderItems`][__link13] operation that you must drain until `next_line` returns `Ok(None)` or an error.
Dropping it early cancels the reader with [`ErrorKind::Cancelled`][__link14].
After the producer reaches EOF (end of input), call [`ByteReader::finish`][__link15] and drain the final operation to emit any trailing unterminated record.
`finish` consumes the reader so later pushes fail to compile.

```rust
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::ByteReader;

let mut reader = ByteReader::<Csv>::new(ParseOptions::new())?;
let mut cities = Vec::new();

for bytes in [&b"city\nBos"[..], &b"ton\nSydney"[..]] {
    let mut items = reader.push(bytes)?;
    while let Some(mut line) = items.next_line()? {
        cities.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
    }
}

let mut tail = reader.finish()?;
while let Some(mut line) = tail.next_line()? {
    cities.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
}

assert_eq!(cities, ["Boston", "Sydney"]);
```

## Getting data out of a record

[`next_line`][__link16] finds only where the record ends and does not split fields.
You choose the record representation per record on [`Line`][__link17], so one loop can stay cheap for most rows and parse fully only when needed.
Everything in this section applies to all three readers.

|From a `Line`|You get|Lifetime|Allocates|
|-------------|-------|--------|---------|
|[`record`][__link18]|A borrowed [`Record`][__link19]|Tied to the line|No, unless a field is escaped|
|[`read_byte_record_into`][__link20]|A reusable owned [`ByteRecord`][__link21]|Yours to keep|Only to grow the buffer|
|[`read_text_record_into`][__link22]|A reusable owned [`TextRecord`][__link23]|Yours to keep|Only to grow the buffer|
|[`decoded`][__link24]|Your own struct, via [`encoding::CsvDecode`][__link25]|Your choice|Only what your fields need|

### Borrowed or owned

[`Record`][__link26] is the zero-copy form and the fastest choice.
Its fields point directly into parser bytes, so building it records only field boundaries.
Because a `Record` borrows the line, the parser cannot advance while you hold it.
Read what you need through [`get`][__link27], [`get_str`][__link28], or [`parse`][__link29], and move on.
`get_str` tests UTF-8 only on the field you request, so reading text does not require a `TextRecord`.
[`FromBytes`][__link30] is the extension point for parsing custom field types.

[`ByteRecord`][__link31] and [`TextRecord`][__link32] are the owned forms for records that must outlive the line.
Use them when collecting into a `Vec` or sending rows to another thread.
Both copy bytes, and both support reuse.
Declare one record outside the loop and fill it with [`read_byte_record_into`][__link33] on each iteration.
Once the buffer grows to fit, steady-state reading stops allocating.
Creating a fresh record on every iteration allocates on every row.

The lending lifetime is enforced by the type system:

```rust
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

let mut reader =
    SliceReader::<Csv>::new("a\n1\n2\n", ParseOptions::new()).unwrap();
let mut kept = Vec::new();
while let Some(mut line) = reader.next_line().unwrap() {
    kept.push(line.record().unwrap());
}
```

directly to combine advancement and parsing in one call.
[`ReaderItems::read_byte_record_into`][__link34]
and [`ReaderItems::read_text_record_into`][__link35]
provide the same fused operation for a sans-I/O [`stream::ByteReader`][__link36] stream.
A `false` result finishes the current chunk until you push more bytes or call `finish`.

The two owned types differ only in UTF-8 testing.
[`ByteRecord`][__link37] holds raw bytes without encoding rules, so it handles non-UTF-8 data and runs faster.
[`TextRecord`][__link38] tests UTF-8 once during parsing and returns `&str` on every access.
Use [`ByteRecord`][__link39] unless you need `&str`.

Each record kind also has an iterator method ([`byte_records`][__link40], [`text_records`][__link41], [`decoded_records`][__link42], and [`deserialized_records`][__link43]) for whole-document loops.
Iterator items are owned because a Rust iterator cannot return values that borrow from itself.
Use a cursor loop over [`next_line`][__link44] when you want borrowed records.

### Typed rows

Typed decoding is the usual destination. Derive [`CsvDecode`][__link45] and columns
are matched by name when the document has headers, positionally when it
does not:

```rust
use coseva::config::ParseOptions;
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

#[derive(CsvDecode)]
struct City<'row> {
    name: &'row str,
    population: u64,
}

let mut reader =
    SliceReader::<Csv>::new(b"name,population\nBoston,650706\n", ParseOptions::new())?;
let mut line = reader
    .next_line()?
    .ok_or_else(|| std::io::Error::other("expected one record"))?;
let city: City<'_> = line.decoded()?;

assert_eq!(city.name, "Boston");
assert_eq!(city.population, 650_706);
```

#### Customizing derived fields

`CsvDecode` and `CsvEncode` bind named fields to headers. Their `#[csv]`
attributes handle schema differences without introducing a second record
type:

|Attribute|Applies to|Purpose|
|---------|----------|-------|
|`rename = "name"`|Both|Bind a field to a differently named column|
|`alias = "name"`|Decode|Accept an additional input spelling. Repeatable.|
|`default`|Decode|Use `Default::default()` for missing or empty input|
|`skip`|Both|Exclude the field from CSV|
|`parse_with = "path"`|Decode|Decode with an application function|
|`format_with = "path"`|Encode|Encode with an application function|

Use `Option<T>` when absence must stay distinct from `T::default()`.
A custom parser receives the raw field bytes, so application types do not need a trait implementation in this crate.
`CsvEncode` rejects `alias` because an emitted column can have only one name.
An alias that repeats any field name or another alias causes a compile error.

## Decoding versus Serde

turn a record into your own type, and both can borrow from the parser.
They differ in what stands between the bytes and your struct.

[`CsvDecode`][__link46] is generated specifically for CSV and is the faster default.
Serde routes records through its format-independent data model, trading speed for compatibility with the Serde ecosystem.

Use [`CsvDecode`][__link47] by default.
Choose Serde when you need features that native decoding does not provide.
Those include existing external types that derive `Deserialize`, `#[serde(...)]` attributes such as flattening, or types shared across multiple formats.

```rust
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use serde::Deserialize;

#[derive(Deserialize)]
struct Measurement {
    station: String,
    #[serde(rename = "temp_c")]
    celsius: f64,
}

let input = "station,temp_c\nKBOS,21.5\nKSFO,17.25\n";
let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
let rows: Vec<Measurement> = reader
    .deserialized_records::<Measurement>()
    .collect::<Result<_, coseva::Error>>()?;
assert_eq!(rows[1].celsius, 17.25);
```

In either path, prefer a borrowing struct with `&'row str` fields over an owning struct with `String` fields.
A borrowing struct points at bytes the parser already holds, so reading an unquoted text column does not allocate.
An owning struct copies every string into a new heap allocation.
Use owning types when the row must outlive the line, which the `_records` iterators also require, and use borrowing types everywhere else.

When the whole document is wanted and the parser is not, [`decode_from_slice`][__link48],
iterator of owned records that owns its reader, so unlike
[`decoded_records`][__link49] it can be returned from
the expression that built it. They stream rather than collect, so only
[`decode_from_slice`][__link50] holds the document in memory, and only because the
caller already did.

## Writing

Writing mirrors reading. Pick the front end that matches where the bytes
need to go:

|Writer|Use it when|
|------|-----------|
|[`stream::adapters::BytesWriter`][__link51]|You want the finished document in memory as [`bytesbuf::BytesView`][__link52], `Vec<u8>`, or `String`|
|[`stream::RecordWriter`][__link53]|Sans-I/O chunked encoding into caller-routed [`bytesbuf::BytesView`][__link54] chunks|
|stream or writer rather than a file.||

```rust
use bytesbuf::mem::GlobalPool;
use coseva::config::EmitOptions;
use coseva::encoding::CsvEncode;
use coseva::format::Csv;
use coseva::stream::adapters::BytesWriter;

#[derive(CsvEncode)]
struct City {
    name: &'static str,
    population: u64,
}

let memory = GlobalPool::new();
let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
writer.push_header::<City>()?;
writer.push_encoded(&City {
    name: "Washington, D.C.",
    population: 689_545,
})?;

// Quoting happens only where the data requires it.
assert_eq!(
    writer.finish_vec()?,
    b"name,population\n\"Washington, D.C.\",689545\n",
);
```

A streaming writer can target a file, socket, or any other [`Write`][__link55].
Calling `finish` flushes remaining chunks and `into_inner` returns the
destination:

```rust
use bytesbuf::mem::GlobalPool;
use coseva::config::EmitOptions;
use coseva::format::Csv;
use coseva::stream::adapters::IoWriter;

let memory = GlobalPool::new();
let mut writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory)?;
writer.push(["city", "population"])?;
writer.finish()?;
let bytes = writer.into_inner().map_err(|_| "writer did not finish")?;
assert_eq!(bytes, b"city,population\n");
```

### Controlling output

[`config::Quoting`][__link56] selects necessary, always, non-numeric, never, or raw quoting.
The dialect still controls delimiters, escapes, and record endings.
`IoWriter::finish` flushes remaining chunks before `IoWriter::into_inner` returns the sink.
That lets you observe and retry a destination write failure instead of losing buffered bytes on drop.

```rust
use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FormatOptions, Quoting};
use coseva::stream::adapters::BytesWriter;

let memory = GlobalPool::new();
let format = FormatOptions::CSV.quoting(Quoting::Always);
let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
writer.push(["Boston", "650706"])?;
assert_eq!(writer.finish_vec()?, b"\"Boston\",\"650706\"\n");
```

### Writing for spreadsheets

The writer quotes and escapes fields as the format requires, but it does not change their content.
No format neutralizes a field that starts with `=`, `+`, `-`, `@`, a tab, or a carriage return, and that includes [`config::FormatOptions::EXCEL`][__link57].
A spreadsheet program such as Excel can evaluate such a field as a formula.
This attack is called CSV injection or formula injection.

When you write untrusted text for spreadsheet users, neutralize the fields before emitting them.
A common mitigation puts a single quote (`'`) in front of each field that starts with one of these characters.
The prefix also changes legitimate values such as `-5`, so apply it only to free-text columns.

```rust
use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FormatOptions};
use coseva::stream::adapters::BytesWriter;

fn neutralize(field: &str) -> String {
    if field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{field}")
    } else {
        field.to_owned()
    }
}

let memory = GlobalPool::new();
let mut writer = BytesWriter::with_options(FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
writer.push(["Boston", "=SUM(A1:A9)"].map(neutralize))?;
assert_eq!(writer.finish_vec()?, b"\xEF\xBB\xBFBoston,'=SUM(A1:A9)\r\n");
```

## Formats

[`config::FormatOptions`][__link58] describes one CSV-shaped format, and the same value configures both readers and writers so a round trip names its format once.
Presets cover common formats such as [`CSV`][__link59], [`TSV`][__link60], [`SEMICOLON`][__link61], [`EXCEL`][__link62], [`POSTGRES_COPY_CSV`][__link63], and [`MYSQL`][__link64].
Every setter is `const`, so you can declare a custom format once as a constant.

Invocation-specific policy lives in [`config::ParseOptions`][__link65] and [`config::EmitOptions`][__link66].
Those types control header handling, field-count enforcement, resource limits, and buffer or chunk sizes.

```rust
use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::stream::adapters::SliceReader;

const HOUSE_FORMAT: FormatOptions = FormatOptions::TSV.comment(Some(b'#'));

let mut reader = SliceReader::with_options(
    b"# a comment\nBoston\t650706\n",
    HOUSE_FORMAT,
    ParseOptions::new().headers(Headers::None),
)?;
let mut line = reader
    .next_line()?
    .ok_or_else(|| std::io::Error::other("expected one record"))?;
assert_eq!(line.record()?.get_str(0)?, Some("Boston"));
```

### Naming the format at compile time

Use [`with_options`][__link67] when a format arrives at run time.
Common formats are recognized automatically and need no extra setup.
Use [`csv_format!`][__link68] when a custom format is fixed in source and used repeatedly.
That macro gives the format a type and tests it at compile time.

```rust
use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::csv_format;
use coseva::stream::adapters::SliceReader;

csv_format! {
    /// Our upstream system's pipe-delimited export.
    pub struct Upstream = FormatOptions::CSV.delimiter(b'|');
}

let mut reader = SliceReader::<Upstream>::new(
    b"Boston|650706\n",
    ParseOptions::new().headers(Headers::None),
)?;
let mut line = reader
    .next_line()?
    .ok_or_else(|| std::io::Error::other("expected one record"))?;
assert_eq!(line.record()?.get_str(0)?, Some("Boston"));
```

#### Choosing between `new` and `with_options`

The two constructors differ in when the format is known, not in what they parse.
[`with_options`][__link69] takes the format as a value, so it can come from a flag or configuration file.
[`new`][__link70] takes the format as a type parameter, so it must be known at compile time.
Choose based on where the format comes from.

Declaring a format with `csv_format!` also tests it at compile time.
An unusable combination, such as a delimiter equal to the quote byte, fails to compile instead of failing when you build a parser.
Each declared format adds specialized code, so reserve declarations for custom formats on hot paths.
See the `static_formats` example and the
[performance report][__link71].

### Common input policies

Format and parse configuration compose instead of selecting mutually exclusive modes:

|Need|Configuration|
|----|-------------|
|Headerless input|[`config::Headers::None`][__link72]|
|Comments|[`config::FormatOptions::comment`][__link73]|
|Skip physical blank lines|[`config::FormatOptions::blank_records`][__link74]|
|Database NULL sentinels|[`config::FormatOptions::nulls`][__link75]|
|Surrounding whitespace|[`config::FormatOptions::trim`][__link76]|
|Deliberately permissive syntax|[`config::Syntax::Compatible`][__link77]|
|Per-record resource bounds|[`config::Limits`][__link78]|

Headerless input must be selected explicitly.
Otherwise the reader consumes the first record as headers.
NULL is distinct from both an empty field and a missing field, and you can test it with [`Record::is_null`][__link79].

```rust
use coseva::config::{BlankRecords, FormatOptions, Headers, Nulls, ParseOptions, Whitespace};
use coseva::stream::adapters::SliceReader;

let format = FormatOptions::CSV
    .comment(Some(b'#'))
    .blank_records(BlankRecords::Skip)
    .nulls(Nulls::Mysql)
    .trim(Whitespace::ALL);
let options = ParseOptions::new().headers(Headers::None);
let mut reader = SliceReader::with_options(b"# export\n\n Boston ,\\N\n", format, options)?;

let mut line = reader.next_line()?.ok_or("expected a record")?;
let record = line.record()?;
assert_eq!(record.get_str(0)?, Some("Boston"));
assert_eq!(record.is_null(1), Some(true));
```

#### Working with headers

[`stream::adapters::SliceReader::headers`][__link80] returns the active header record.
[`stream::adapters::SliceReader::header_index`][__link81] resolves the first matching column, while
[`stream::adapters::SliceReader::header_indices`][__link82] returns every position when names are
duplicated. Filters, typed decoding, projections, and Serde maps never pick
one of several columns sharing a name: they report the name as ambiguous.
[`stream::adapters::SliceReader::set_headers`][__link83] supplies application-defined headers without
consuming them from the document. The I/O and sans-I/O readers provide the
same operations.

[Errors and strictness](#errors-and-strictness) explains compatibility configuration, recovery, and resource limits.

For a file larger than memory, use `IoReader` for bounded buffered I/O or pass a safely managed memory map to `SliceReader`.
Mapped fields borrow directly from mapped pages, and the caller must uphold the file-lifetime safety contract of the mapping library.

```rust
use std::io::Write;

use coseva::config::{FormatOptions, ParseOptions};
use coseva::stream::adapters::SliceReader;

let mut file = tempfile::NamedTempFile::new()?;
file.write_all(b"city,population\nBoston,650706\nSydney,5231150\n")?;
file.flush()?;

// SAFETY: this test owns the file and does not mutate or truncate it while
// the mapping exists.
let mapped = unsafe { memmap2::Mmap::map(file.as_file())? };
let mut reader = SliceReader::with_options(&*mapped, FormatOptions::CSV, ParseOptions::new())?;

let mut total = 0_u64;
while let Some(mut line) = reader.next_line()? {
    total += line.record()?.parse::<u64>(1)?.unwrap_or_default();
}
assert_eq!(total, 5_881_856);
```

## Reading less

The fastest way to parse a field is to never parse it. Most CSV work reads
a document far larger than the answer it wants, and coseva gives you three
ways to say so up front.

### Skip records you do not want

A [`Predicate`][__link84] runs inside the reader rather than after parsing.
[`next_matching_line`][__link85] tests the raw bytes of one column during scanning.
A record that fails is never split into fields, unescaped, or converted, so only matching rows reach your loop.

The gain scales with how many records you reject.
Filtering in application code parses every record before testing it, while pushdown skips that work for rejected records.
Pushdown adds a small cost when almost every record matches, so use it when you expect to reject a large share of the input.
Predicates accept a column index or a header name and support equality, containment, prefix, and suffix matching through [`MatchKind`][__link86].

```rust
use coseva::Predicate;
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

let input = "city,country\nBoston,US\nSydney,AU\nDallas,US\n";
let predicate = Predicate::equals("country", "US");
let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
let mut cities = Vec::new();

while let Some(mut line) = reader.next_matching_line(&predicate)? {
    cities.push(line.record()?.get_str(0)?.unwrap_or_default().to_owned());
}
assert_eq!(cities, ["Boston", "Dallas"]);
```

### Read only the columns you want

Name only the columns you actually need on your decoded or deserialized
struct. Columns you do not name are located but never unescaped and never
converted.

When you choose columns at run time instead of in a struct definition, [`FieldProjection`][__link87] resolves them once.
[`Record::project`][__link88] then returns only those fields in the requested order.

```rust
use coseva::FieldProjection;
use coseva::config::ParseOptions;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

let input = "city,country,population\nBoston,US,650706\n";
let mut reader = SliceReader::<Csv>::new(input, ParseOptions::new())?;
let headers = reader.headers()?.ok_or("expected headers")?.clone();
let projection = FieldProjection::from_headers(&headers, ["population", "city"])?;

let mut line = reader.next_line()?.ok_or("expected a record")?;
let record = line.record()?;
let selected: Vec<&[u8]> = record.project(&projection).flatten().collect();
assert_eq!(selected, [&b"650706"[..], &b"Boston"[..]]);
```

### Skip straight to a record

once and then seeks directly to any record, instead of rescanning the
document to reach it. Worth it when you will read the same file many times,
or need random access rather than a pass.

```rust
use coseva::index::{CsvIndex, IndexOptions};

let source = "city,population\nBoston,650706\nSydney,5312163\nDallas,1304379\n";
let index = CsvIndex::build(source, IndexOptions::default())?;
let mut parser = index.parser_at(source, 2)?;
let mut line = parser.next_line()?.ok_or("expected an indexed record")?;
assert_eq!(line.record()?.get_str(0)?, Some("Sydney"));
```

For persistent indexes, build in memory with
itself is too large to retain in memory.

## Errors and strictness

Parsing is strict by default.
Quotes inside unquoted fields, bytes after a closing quote, invalid escapes, and unterminated quoted fields all return errors.
Every [`Error`][__link89] carries a [`Location`][__link90] with byte offset, line, record, and field.
A syntax error fails that reader for the rest of the current stream because later offsets are no longer reliable.

You can accept non-standard input selectively through [`config::Syntax::Compatible`][__link91] and an explicit [`config::Recovery`][__link92] policy.
Resource limits ([`config::Limits`][__link93]) run during scanning before a hostile document can trigger a large allocation.

To restart from a known-good state, use [`stream::adapters::SliceReader::seek`][__link94],
[`stream::ByteReader::reset`][__link95] before starting a new pushed stream.

Conversion through [`Line::decoded`][__link96] keeps the full location from the reader and includes any derived field name.
Converting an isolated field with [`Record::parse`][__link97] reports its field index but has no document context.

```rust
use coseva::config::ParseOptions;
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;

#[derive(Debug, CsvDecode)]
struct Row {
    population: u64,
}

let mut reader = SliceReader::<Csv>::new("population\nnot-a-number\n", ParseOptions::new())?;
let mut line = reader.next_line()?.ok_or("expected a record")?;
let error = line.decoded::<Row>().expect_err("invalid number");
assert_eq!(error.location().record, 1);
assert_eq!(error.field_name(), Some("population"));
```

## Feature flags

|Feature|Default|Adds|
|-------|-------|----|
|`derive`|no|`#[derive(CsvDecode)]` and `#[derive(CsvEncode)]`|
|`serde`|no|Serde deserialization and serialization (implies `std`)|
|`parallel`|no|Parallel whole-slice processing (implies `std`)|
|`multibyte`|no|Multi-byte delimiters and record terminators|
|`compact_str`|no|`CompactString` field conversion|

The `compact_str` feature implements [`FromBytes`][__link98], [`DecodeField`][__link99], and [`EncodeField`][__link100] for `compact_str::CompactString`.
That type becomes part of the public API of this crate while the feature is enabled.
`compact_str` is still below 1.0, so upgrading to its next breaking release is a breaking change for callers who enable this feature.

With default features disabled, the crate runs in `no_std` with `alloc`.
The target must support pointer-width atomics (indivisible operations on pointer-sized values).
[`stream::ByteReader`][__link101], [`stream::RecordWriter`][__link102], [`stream::adapters::SliceReader`][__link103], [`stream::adapters::BytesWriter`][__link104], records, typed decoding and encoding, and field projection all stay available.
Only buffered I/O and filesystem access require `std`.

```toml
coseva = { version = "0.1", default-features = false }
```

## Examples

The `examples/` directory holds a runnable program per topic:
`quickstart`, `io`, `typed_decode`, `writing`, `dialects`,
`static_formats`, `filtering`, `projection`, `indexed`, `errors`,
`serde_roundtrip`, `split_and_append`, and `push`.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/coseva">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbkqS75fod_r0bdode_SItqcIb1GKPDi8_cMUbtGMBNT6tVaBhZIWCZFJlYWT2gmVXcml0ZfaCaGJ5dGVzYnVmZjAuMTYuMIJmY29zZXZhZTAuMS4wgnRkZXNlcmlhbGl6ZWRfcmVjb3Jkc_Y
 [__link0]: https://github.com/microsoft/oxidizer/blob/main/crates/coseva/docs/PERF.md
 [__link1]: https://docs.rs/coseva/0.1.0/coseva/stream/index.html
 [__link10]: https://crates.io/crates/Read
 [__link100]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::EncodeField
 [__link101]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader
 [__link102]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::RecordWriter
 [__link103]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader
 [__link104]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::BytesWriter
 [__link11]: https://crates.io/crates/Read
 [__link12]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader::push
 [__link13]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ReaderItems
 [__link14]: https://docs.rs/coseva/0.1.0/coseva/?search=ErrorKind::Cancelled
 [__link15]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader::finish
 [__link16]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::next_line
 [__link17]: https://docs.rs/coseva/0.1.0/coseva/?search=Line
 [__link18]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::record
 [__link19]: https://docs.rs/coseva/0.1.0/coseva/?search=Record
 [__link2]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters
 [__link20]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::read_byte_record_into
 [__link21]: https://docs.rs/coseva/0.1.0/coseva/?search=ByteRecord
 [__link22]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::read_text_record_into
 [__link23]: https://docs.rs/coseva/0.1.0/coseva/?search=TextRecord
 [__link24]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::decoded
 [__link25]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::CsvDecode
 [__link26]: https://docs.rs/coseva/0.1.0/coseva/?search=Record
 [__link27]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::get
 [__link28]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::get_str
 [__link29]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::parse
 [__link3]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader
 [__link30]: https://docs.rs/coseva/0.1.0/coseva/?search=FromBytes
 [__link31]: https://docs.rs/coseva/0.1.0/coseva/?search=ByteRecord
 [__link32]: https://docs.rs/coseva/0.1.0/coseva/?search=TextRecord
 [__link33]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::read_byte_record_into
 [__link34]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ReaderItems::read_byte_record_into
 [__link35]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ReaderItems::read_text_record_into
 [__link36]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader
 [__link37]: https://docs.rs/coseva/0.1.0/coseva/?search=ByteRecord
 [__link38]: https://docs.rs/coseva/0.1.0/coseva/?search=TextRecord
 [__link39]: https://docs.rs/coseva/0.1.0/coseva/?search=ByteRecord
 [__link4]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader
 [__link40]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::byte_records
 [__link41]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::text_records
 [__link42]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::decoded_records
 [__link43]: https://crates.io/crates/deserialized_records
 [__link44]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::next_line
 [__link45]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::CsvDecode
 [__link46]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::CsvDecode
 [__link47]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::CsvDecode
 [__link48]: https://docs.rs/coseva/0.1.0/coseva/?search=decode_from_slice
 [__link49]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::decoded_records
 [__link5]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader
 [__link50]: https://docs.rs/coseva/0.1.0/coseva/?search=decode_from_slice
 [__link51]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::BytesWriter
 [__link52]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesView
 [__link53]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::RecordWriter
 [__link54]: https://docs.rs/bytesbuf/0.16.0/bytesbuf/?search=BytesView
 [__link55]: https://crates.io/crates/Write
 [__link56]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Quoting
 [__link57]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::EXCEL
 [__link58]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions
 [__link59]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::CSV
 [__link6]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader
 [__link60]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::TSV
 [__link61]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::SEMICOLON
 [__link62]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::EXCEL
 [__link63]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::POSTGRES_COPY_CSV
 [__link64]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::MYSQL
 [__link65]: https://docs.rs/coseva/0.1.0/coseva/?search=config::ParseOptions
 [__link66]: https://docs.rs/coseva/0.1.0/coseva/?search=config::EmitOptions
 [__link67]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::with_options
 [__link68]: `csv_format!`
 [__link69]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::with_options
 [__link7]: https://crates.io/crates/Read
 [__link70]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::new
 [__link71]: https://github.com/microsoft/oxidizer/blob/main/crates/coseva/docs/PERF.md
 [__link72]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Headers::None
 [__link73]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::comment
 [__link74]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::blank_records
 [__link75]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::nulls
 [__link76]: https://docs.rs/coseva/0.1.0/coseva/?search=config::FormatOptions::trim
 [__link77]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Syntax::Compatible
 [__link78]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Limits
 [__link79]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::is_null
 [__link8]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader::push
 [__link80]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::headers
 [__link81]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::header_index
 [__link82]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::header_indices
 [__link83]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::set_headers
 [__link84]: https://docs.rs/coseva/0.1.0/coseva/?search=Predicate
 [__link85]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::next_matching_line
 [__link86]: https://docs.rs/coseva/0.1.0/coseva/?search=MatchKind
 [__link87]: https://docs.rs/coseva/0.1.0/coseva/?search=FieldProjection
 [__link88]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::project
 [__link89]: https://docs.rs/coseva/0.1.0/coseva/?search=Error
 [__link9]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ReaderItems
 [__link90]: https://docs.rs/coseva/0.1.0/coseva/?search=Location
 [__link91]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Syntax::Compatible
 [__link92]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Recovery
 [__link93]: https://docs.rs/coseva/0.1.0/coseva/?search=config::Limits
 [__link94]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::adapters::SliceReader::seek
 [__link95]: https://docs.rs/coseva/0.1.0/coseva/?search=stream::ByteReader::reset
 [__link96]: https://docs.rs/coseva/0.1.0/coseva/?search=Line::decoded
 [__link97]: https://docs.rs/coseva/0.1.0/coseva/?search=Record::parse
 [__link98]: https://docs.rs/coseva/0.1.0/coseva/?search=FromBytes
 [__link99]: https://docs.rs/coseva/0.1.0/coseva/?search=encoding::DecodeField
