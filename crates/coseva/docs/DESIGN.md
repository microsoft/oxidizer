# coseva architecture

`coseva` is a family of Rust crates that reads and writes CSV and similar delimited formats.
The design separates byte transport, record framing, field parsing, and typed conversion.
Because each layer is separate, callers can combine layers without duplicating the CSV grammar.

This document explains that architecture and its design principles.
It is not an API tutorial, an implementation guide, or a performance report.
Public API usage belongs in the crate documentation.
Changeable internal mechanisms belong in [`IMPLEMENTATION.md`](IMPLEMENTATION.md).
Measured numbers belong in [`PERF.md`](PERF.md).

## Design philosophy

### Bytes are the source of truth

CSV is a byte-oriented format.
Parsing starts with `&[u8]`, and the core grammar does not require UTF-8.
UTF-8 inspection is an explicit step when callers convert to `TextRecord`, `&str`, or a text field type.

This design supports binary-tolerant CSV.
Encoding errors stay local to the operation that requests text, and the parser does not scan the same bytes for UTF-8 more than once.

### Ownership follows the consumer

A borrowed view is the cheapest useful form.
A `Record` points into the active input slice, pushed chunk, or reader refill window for ordinary unescaped fields, and into reusable parser scratch storage when unescaping or chunk reassembly transforms a field.
Every slice returned from a `Record` is bounded by the current record borrow on `Line`.
`ByteRecord` and `TextRecord` hold owned data that survives after the parser advances.
Callers can reuse owned records so steady-state loops keep buffer capacity instead of allocating on every row.

The design supports four ownership models:

- Borrowed records serve immediate inspection, filtering, and aggregation.
- Owned byte records store and move raw bytes without requiring UTF-8.
- Owned text records test UTF-8 once and provide persistent string access.
- Typed rows convert directly into application structs.

### Policy is explicit and orthogonal

A format answers structural questions such as delimiter, quote, escape, and record ending.
Parse and emit configuration answers behavioral questions such as header handling, limits, whitespace, NULL conventions, field counts, and recovery.
Keeping those concerns separate makes built-in formats reusable, lets callers compose custom formats, and keeps the core engine independent of any single CSV dialect.

### Readers and writers share semantics

Input readers differ in how bytes arrive, not in what those bytes mean.
`stream::ByteReader`, `stream::adapters::SliceReader`, and `stream::adapters::IoReader` all drive the same parsing engine and expose the same `Line` and record types.
Output writers differ in where encoded chunks go while sharing one emission core.
`stream::RecordWriter`, `stream::adapters::BytesWriter`, and `stream::adapters::IoWriter` produce identical CSV output for the same format and emit configuration.
Changing byte transport must not change quoting, escaping, headers, locations, or errors.

### Work is deferred until requested

Finding a record boundary and parsing its fields are separate phases.
Advancing a parser returns a `Line`, which marks the current record without splitting, decoding, or copying it.
The caller then asks for the view it needs.
This separation avoids owned copies and typed conversion when a caller skips, filters, counts, or reads only part of a record.

### Fast paths preserve one grammar

Common formats use specialized scanning and parsing paths.
Every optimized path must agree with the general grammar and reject any input or configuration it cannot handle.

The architecture separates three steps:

- Policy resolution determines what the document means.
- Mechanism selection picks how to perform equivalent work.
- Limit and syntax enforcement keeps rules identical across optimized and general paths.

## The crate family

The workspace contains four crates with distinct roles:

| Crate | Role |
|---|---|
| `coseva` | The public parsing, record, decoding, encoding, indexing, parallel-processing API, and the `csv_format!` macro |
| `coseva_unsafe` | Private low-level byte, span, storage, and architecture-specific search primitives |
| `coseva_macros` | The proc-macro entry points for `CsvDecode` and `CsvEncode` |
| `coseva_macros_impl` | The ordinary Rust library that parses derive attributes and generates macro expansions |

The main crate forbids `unsafe` code.
Operations that need CPU intrinsics or bounded raw memory live in `coseva_unsafe`, and every public function in `coseva_unsafe` is safe to call.
That boundary keeps the public API in safe Rust while isolating low-level safety contracts inside one small crate.

The macro entry-point crate stays thin.
`coseva_macros` handles token-stream integration.
`coseva_macros_impl` parses attributes and generates code as an ordinary library that unit tests can run directly.

```text
                         ┌────────────────────┐
                         │      coseva        │
                         │ public data model, │
                         │ readers, writers   │
                         └─────────┬──────────┘
                                   │ safe low-level operations
                         ┌─────────▼──────────┐
                         │   coseva_unsafe    │
                         │ search and storage │
                         └────────────────────┘

    derive use             proc-macro boundary          code generation
┌──────────────┐          ┌──────────────────┐         ┌─────────────────────┐
│ application  ├─────────►│  coseva_macros   ├────────►│ coseva_macros_impl  │
└──────────────┘          └──────────────────┘         └─────────────────────┘
```

## Reading architecture

Reading proceeds through six conceptual phases.
A fast path can fuse adjacent phases if it preserves the exact behavior of each phase.

```text
format + parse policy
          │
          ▼
    source adaptation
          │
          ▼
     record framing
          │
          ▼
       current Line
          │
          ├────────► borrowed Record
          ├────────► reusable ByteRecord
          ├────────► reusable TextRecord
          ├────────► CsvDecode target
          └────────► Serde target
```

### 1. Format and policy resolution

`format` defines the structural dialect.
Built-in static formats such as `Csv`, `Tsv`, and `Rfc4180` encode format choices in the type system.
`Dynamic` supports runtime-selected configuration.
Static and dynamic formats map to the same internal configuration so later phases use one architecture.

`config` defines parsing policy through small value types for independent choices.
When a caller constructs a parser, the crate makes sure that those choices are consistent.
It then resolves them into engine state, header policy, limits, and eligible fast paths.

### 2. Source adaptation

The streaming core lives in `stream`, and ready-made adapters live in `stream::adapters`.
The three readers differ only in how bytes enter the engine:

| Reader | Source model | Lifetime model |
|---|---|---|
| `stream::ByteReader` | Caller-supplied byte chunks | Plain fields of complete records borrow from the current chunk; chunk-spanning fields and fields requiring unescaping borrow from internal buffers or parser scratch, bounded by the current `Line` |
| `stream::adapters::SliceReader` | One complete borrowed byte slice | Plain fields borrow from the input slice and fields requiring unescaping borrow from parser scratch, bounded by the current `Line` |
| `stream::adapters::IoReader` | A blocking `Read` source | Plain fields borrow from the reader's bounded refill window and fields requiring unescaping borrow from parser scratch, bounded by the current `Line` |

`ByteReader` is the sans-I/O (parsing without built-in input or output calls) core.
Each `push` call returns a `ReaderItems` operation that the caller drains until `next_line` returns `Ok(None)` or an error.
Dropping an undrained `ReaderItems` cancels the reader with `ErrorKind::Cancelled`, and `finish` consumes the reader to emit any final unterminated record.

`SliceReader` owns no transport buffer and borrows directly from the input slice.
`IoReader` wraps `ByteReader` over a fixed-size refill window and handles reads, compaction, and end of stream.

All three readers present a contiguous byte window to the engine.
The streaming layer retains or reassembles any record that crosses a chunk boundary.
The CSV grammar does not know whether bytes came from a slice, a file, or a callback.

### 3. Record framing

The engine first finds the next logical record.
Logical boundaries depend on quoted fields, escape rules, comments, blank-record policy, and configured record endings rather than newline bytes alone.

Framing also tracks document position.
Byte offsets, physical lines, and logical record indices attach to errors and records in the same way across all source models.
A streaming reader rebases window-relative positions to absolute stream positions before exposing them.

Framing produces a `Line`.
`Line` holds a borrow that proves one record is current and stops the parser from advancing while a view into that record exists.

### 4. Field discovery

When a caller requests a record view, the engine applies the selected dialect to find field boundaries, quoted regions, escapes, NULL markers, and field policy.

Structural search finds bytes that affect the grammar.
Common single-byte formats use block-oriented SIMD (single instruction, multiple data) search.
Portable scalar code handles short tails, unsupported targets, and general configurations under the same engine contract.

Field boundaries are stored as compact spans (start-and-end offset pairs).
A span normally points into the current active buffer (the caller's slice for `SliceReader`, the current chunk or reassembly buffer for `ByteReader`, or the refill window for `IoReader`).
If unescaping changes the bytes of a field, that field points into reusable scratch storage (a temporary byte buffer) instead.
Ordinary fields stay borrowed without copying, and every slice exposed through `Record` (including `Record::project`) remains bounded by the current record borrow on `Line` rather than the lifetime of the original input.

### 5. Record representation

The record layer turns discovered fields into three types:

- `Record` is a borrowed view of resolved field spans over the active input or refill window and reusable parser scratch storage, valid until the current `Line` is dropped and the parser advances.
- `ByteRecord` owns decoded field bytes in one contiguous buffer with a compact field-boundary index.
- `TextRecord` owns the same logical record after UTF-8 inspection and exposes text fields.

These types are views of the same parsed structure, not separate grammars.
Borrowed and owned forms preserve field order, NULL state, source locations, and record identity.

### 6. Projection, filtering, and typed interpretation

Five interpretation layers sit above parsing:

- `FieldProjection` selects fields from an already discovered record; yielded slices remain bounded by the current `Record` borrow.
- `Predicate` compares parsed field bytes (after CSV quoting and escaping, without UTF-8 decoding) against a byte literal and yields only matching records. When the reader path, dialect, and predicate allow it, the parser can skip non-matching records directly in the serialized input without changing which records match.
- `FromBytes` converts an individual field.
- `CsvDecode` maps a record directly into a typed value.
- The optional Serde layer presents records through the Serde data model.

Named operations resolve columns through the header subsystem.
The parser builds the header lookup once and reuses it, while positional documents skip name resolution.
Aliases and projections resolve into column mappings before the row loop whenever the API allows it.

Native decoding and Serde share parsed records but stay separate interpretation layers.
`CsvDecode` provides generated, CSV-specific field conversion.
Serde provides interoperability for types that already use the Serde data model.

## Writing architecture

Writing mirrors reading in reverse order:

```text
record fields or typed value
            │
            ▼
   field formatting/visiting
            │
            ▼
 quoting, escaping, NULL policy
            │
            ▼
       record framing
            │
            ▼
  BytesView chunks / BytesWriter / IoWriter
```

The shared `emit` layer handles delimiter placement, quoting decisions, escaping, NULL markers, record endings, and rollback of a partially written record.
`stream::RecordWriter` is the sans-I/O core that encodes CSV records into pooled `bytesbuf::BytesView` chunks from a caller-provided `bytesbuf::mem::Memory`.
Adapters in `stream::adapters` wrap `RecordWriter` for common destinations:

| Writer | Destination model |
|---|---|
| `stream::RecordWriter` | Yields pooled `bytesbuf::BytesView` chunks through `WriterChunks` for caller-controlled output |
| `stream::adapters::BytesWriter` | Collects encoded output in memory as `BytesView`, `Vec<u8>`, or `String` |
| `stream::adapters::IoWriter` | Streams encoded chunks to a blocking `Write` sink |

Encoding starts from an existing record, a typed value, or a field-by-field pending record (`PendingRecord`, `PendingBytesRecord`, or `PendingIoRecord`).
`EncodeField` formats one value, `CsvEncode` visits the fields of a typed value, and the optional Serde serializer adapts Serde values to the same emission layer.

Every writer treats each record as a transaction.
If field formatting, syntax rules, or field-count limits fail, the incomplete record is rolled back and never exposed as output.
If caller code panics partway through a record (in an encoder, a `Serialize` implementation, or a field iterator), unwinding rolls the record back.

`RecordWriter` returns a `WriterChunks` iterator on each push, and dropping it before it yields `None` cancels the writer with `ErrorKind::Cancelled`.
`RecordWriter::finish` consumes the writer and returns the final partial chunk, if any.
Permanent CSV format errors stop `RecordWriter` and `IoWriter` and remain visible through `failure`.
Destination I/O errors on `IoWriter` are recoverable because unwritten bytes stay in `pending`.
Calling `flush` or `finish` again writes only the unwritten suffix without duplicating bytes, and `into_inner` returns the destination after `finish` succeeds.

## Shared subsystems

### Configuration and formats

`config` defines the policy types for both readers and writers.
`format` attaches structural format configuration to a static marker type or a dynamic selection.
This split enables compile-time specialization while keeping runtime-defined dialects fully supported.

### Engine

`engine` is the semantic core of reading.
It owns cursor state, framing, headers, limits, scanning, borrowed parsing, owned parsing, and typed mappings.
Readers delegate record semantics to `engine` and own only their source-specific storage.

The engine is private because its state machine is not an independent public API.
Callers interact through `stream` readers and `Line`, which enforce ordering and borrowing rules at compile time.

### Search and unsafe primitives

The engine uses search, span, and record-storage types from `coseva_unsafe`, re-exported through private modules in `coseva`.
The boundary is the safe public surface of `coseva_unsafe`, not a second adapter layer.

`coseva_unsafe::search` provides portable and architecture-specific byte search.
`span`, `record`, `bytes`, and `storage` provide compact data access and mutation primitives.
Each primitive makes sure that bounds and CPU features hold internally so callers stay in safe Rust.
`reclaim` holds the capacity thresholds that both crates use to release spare buffer memory.

### Headers

Headers are parser state, not a special record type.
Depending on policy, the parser reads headers from the document, accepts caller-supplied headers, or disables headers.
Once established, headers map column names to positions for direct lookup, predicates, projections, decoding, and Serde.
Header setup runs before data rows and stays fixed for the lifetime of the parser.

A duplicate column name is ambiguous, and operations that require one column reject it.
Predicates, projections, and Serde maps return `DuplicateHeader`.
Typed decoding returns a decode error for that field, and Serde structs reject the second occurrence of a field they read.
Only `header_index` returns the lowest-numbered column, and `header_indices` returns every column with that name.
Rejecting ambiguous names prevents an attacker from adding a column with a trusted name to bypass a filter while a reader reads a different column.

Name lookup resists crafted input so hash collisions cannot degrade header resolution into quadratic time.
See [`IMPLEMENTATION.md`](IMPLEMENTATION.md#header-name-lookup) for the current lookup mechanism.

### Buffer reuse and reclamation

Readers, owned records, and writers keep allocations across records so steady-state loops do not allocate per row.
Writers also allocate output chunks from a caller-provided `bytesbuf::mem::Memory` pool.
A shared reclamation policy bounds buffer reuse.
One large record can grow a buffer temporarily, and a later allocation or copy path releases excessive spare capacity.
This stops one outlier record from setting the permanent memory footprint of a long-lived reader, writer, or object pool.

### Errors and locations

The `error` module separates error kind (`ErrorKind`), source position (`Location`), and context (`Error`).
Each layer reports the contract it owns.
Transport reports source errors, parsing reports syntax and limit errors, decoding reports conversion errors, and emission reports format and sink errors.

After an error leaves cursor or stream state ambiguous, stateful readers and writers become poisoned (locked in a failed state).
Poisoning stops later calls from returning data as if processing resumed at a known boundary.
Explicit recovery applies only when the reader can find a valid next record.
On `IoWriter`, recovery also applies when the caller retries an unwritten suffix after a transient I/O error.

### Indexing

The optional `index` module stores logical record positions for random access.
An index binds to its source and parsing configuration so seeking cannot silently read offsets under a different document or dialect.

`CsvIndex` holds the index in memory.
`CsvIndexReader` reads positions from disk for indexes and sources larger than RAM.
After seeking to an offset, ordinary parsers decode the CSV data rather than using a second parser.

Treat an index file as trusted input.
Integrity checks catch accidental corruption, mismatched sections, and unsupported format versions, not deliberate tampering.

Loading caps stored limits at `Limits::DEFAULT` unless the caller supplies `IndexOptions`, which also requires the stored format.
Before its first parser, `CsvIndexReader` verifies that the index is intact.
Seeking inspects the source length only.
`validate_reader` scans the full source identity, and that scan covers only a handle that stays open until the seek.

Saving an index to a path replaces any existing target atomically without following symlinks, and a failed write leaves the old index intact.
`CsvIndex::save_to` and `CsvIndex::load_from` are the generic stream forms of `save` and `load`, and `save_to` is not atomic.
See [`IMPLEMENTATION.md`](IMPLEMENTATION.md#index-integrity-and-safe-replacement) for the current digest, format-version, and temporary-file mechanics.

### Parallel processing

The optional `parallel` module splits a complete in-memory document at exact record boundaries and assigns each range to an ordinary `SliceReader`.
Parallelism builds on top of the serial parser instead of duplicating the CSV grammar.

Two consumption models serve different ownership needs.
Borrowed callbacks and folds run in workers without copying records.
Ordered batch consumption transfers owned records to the caller.

Boundary discovery is exact for the supported formats, and unsupported formats are rejected rather than approximated.
Bounded work queues and batches keep memory tied to concurrency rather than document size.

### Iterators and whole-document helpers

`iter`, `consume`, and `generate` adapt the cursor-based core to whole-document workflows.
Iterator items are owned because Rust iterators cannot return values that borrow from a mutable parser across calls.
Convenience functions combine reader or writer setup with those iterators and run through the same engine.

## Feature architecture

The core crate works without `std`.
`SliceReader`, `ByteReader`, `RecordWriter`, `BytesWriter`, formats, records, and native typed conversion require only `core` and `alloc`.

Optional features add capabilities at architectural boundaries:

- `std` enables `IoReader`, `IoWriter`, blocking I/O, and filesystem helpers.
- `derive` re-exports the native derive macros.
- `serde` adds Serde record adapters and Serde support on `ByteRecord`, `TextRecord`, and `Location`.
- `index` adds persistent random access.
- `parallel` adds multithreaded whole-slice processing.
- `multibyte` enables delimiters and record terminators longer than one byte.
- Optional field-type features add field conversions without changing parsing.

`serde`, `index`, and `parallel` enable `std`.
`derive`, `multibyte`, and in-memory field features do not require `std`.
`benchmarking` exposes internal hooks for repository tooling rather than application features.
Feature-gated layers depend inward on the core model, and the core reader does not depend on indexing, parallelism, Serde, or proc macros.

## Major module map

| Module or files | Architectural responsibility |
|---|---|
| `config` | Parse, emit, dialect, limit, header, and recovery policy |
| `format` | Static and dynamic format identity |
| `stream` | Sans-I/O `ByteReader`, `RecordWriter`, chunk buffering, and stream core |
| `stream::adapters` | `SliceReader`, `IoReader`, `BytesWriter`, and `IoWriter` adapters |
| `engine` | Framing, parsing, headers, limits, cursor state, and mapping |
| `reclaim` | Shared capacity reclamation for reusable buffers |
| `line` | Lifetime-safe access to the current logical record |
| `record`, `byte_record`, `text_record` | Borrowed and owned record models |
| `span`, `field_ends`, `field_value` | Compact field representation |
| `search` | Structural and literal-search interface |
| `filter`, `field_projection` | Selective record and field access |
| `encoding`, `from_bytes` | Native typed decoding and encoding |
| `serde` | Serde adapters over the record and emission models |
| `emit` | Shared quoting, escaping, framing, and field visitation |
| `index` | Persistent source-bound record offsets |
| `parallel` | Exact partitioning and parallel slice consumption |
| `iter`, `consume`, `generate` | Iterator and whole-document composition |
| `error` | Error kinds, details, and source locations |

## Architectural invariants

The crate family preserves eleven invariants:

1. A dialect has the same meaning across every reader and writer.
2. Optimized and general parsing paths accept and reject the same records.
3. Borrowed data cannot outlive the parser window that owns its bytes.
4. Bytes are copied only when ownership or transformation requires it.
5. Streaming memory stays bounded by configured buffers and record limits, not total document size.
6. Positions exposed by records, indexes, and errors are absolute and consistent.
7. Header-derived mappings stay fixed after initialization.
8. Failed stateful operations cannot silently resume from an ambiguous position.
9. Indexing and parallelism reuse the serial parser rather than defining new CSV grammars.
10. Unsafe code stays behind safe, narrow functions in `coseva_unsafe`.
11. Split invariance holds: records, errors, and error locations do not depend on how input is split across chunks or `Read` calls. The only exceptions are I/O errors from a `Read` source, cancellation from dropping an undrained operation, and resource-limit errors. For a resource-limit error, the byte offset marks where the limit broke.

These invariants define the contract of the architecture.
Internal algorithms and optimizations can change as long as these boundaries and guarantees stay intact.
