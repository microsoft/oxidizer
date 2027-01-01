# Reference corpora

This directory documents the provenance (origin and license history) of the external CSV test cases in `../../reference_corpora.rs`.
It contains no copied source code.
It holds only a provenance manifest and the upstream license texts for the adapted test data in that Rust file.

## Contents

- `manifest.json` lists one entry for each adopted case. Each entry records the upstream source, exact URL, commit SHA, SPDX license identifier, upstream case name, adaptations, format profile, and expected result. The test harness does not parse this file. The actual input bytes and expected results live as Rust literals in `reference_corpora.rs`. That keeps byte-exact data (such as intentionally invalid UTF-8) out of JSON text.
- `licenses/UNLICENSE-rust-csv.txt` holds the verbatim Unlicense text from BurntSushi/rust-csv.
- `licenses/LICENSE-BSD-3-golang.txt` holds the verbatim BSD-3-Clause text from the Go project for `encoding/csv`.

## Sources used

Two active open-source projects supply the test cases.
Both projects use clear open-source licenses that permit inclusion here.
Each adapted case traces back to a specific upstream commit and test name.

1. BurntSushi/rust-csv uses the Unlicense (dual-licensed with MIT). We adapted 11 cases from `mod tests` in `src/reader.rs`, such as `read_byte_record`, `read_trimmed_records*`, `read_record_unequal_*`, and `headers_on_empty_data`. Their manifest entries and Rust test names use the `rust_csv/` prefix.
2. The Go standard library `encoding/csv` package uses the BSD-3-Clause license. We adapted 34 cases from the `readTests` table in `src/encoding/csv/reader_test.go` and gave them the `go/` prefix. The Go table puts position markers inside its `Input` strings (`§` for a field start, `¶` for a record boundary, `∑` for an error offset). The Go test driver strips those markers before parsing and uses them only to test line and column positions that coseva exposes differently. We removed those markers from every `go/` case and noted that change once in `manifest.json`.

### Sources not used

We excluded the following sources:

- CSV Spectrum invites reuse, but its repository ships no license file. We excluded it until its license is clear.
- CPython `test_csv.py` (PSF-2.0) was excluded to avoid duplicating coverage that the Go and rust-csv cases already provide.
- W3C CSVW focuses on CSV-to-JSON and CSV-to-RDF metadata transforms rather than parser conformance, placing it outside the scope of a parser and emitter test corpus.

We also excluded a few cases from Go to keep the corpus compact.
The excluded Go cases are the lazy-quote group (`LazyQuotes`, `BareQuotes`, `BareDoubleQuotes`, `LazyQuoteWithTrailingCRLF`, `LazyOddQuotes`), because Go uses one `LazyQuotes` flag while coseva uses finer `Recovery` flags.
We also excluded multi-rune non-ASCII delimiter and comment cases.
Default coseva delimiters and comments are single bytes, and multi-byte support is a separate optional feature.
We excluded the synthetic `HugeLines` performance case because it is not a correctness test.
We also excluded repetitive trailing-CR variants beyond three representative cases (`trailing_cr`, `quoted_trailing_cr`, `quoted_trailing_cr_cr`) that already cover that behavior.

## Real differences versus failures

Several adopted cases intentionally expect a different result than the upstream parser produces for the same bytes.
Each such case sets `semantic_difference` in `manifest.json`.
Its Rust test asserts the actual behavior of coseva and explains the difference in a comment.
These differences are deliberate design choices, not bugs:

- Embedded `\r\n` inside a quoted field stays unchanged. Go rewrites an embedded CRLF (carriage return and line feed) or bare CR inside a quoted field to `\n`, while coseva returns the original bytes.
- A bare trailing CR at end of input stays as data. Go strips it as a record ending, while `RecordEnding::Newline` in coseva strips only a CR followed immediately by LF.
- A bare CR immediately after a closing quote at end of input returns `UnexpectedByteAfterQuote`. Go accepts and strips it.
- A field-count mismatch fails the rest of the stream. Go and rust-csv report a wrong-width record and continue reading, while coseva cannot resume after the mismatch and replays the original `FieldCountMismatch` on subsequent `next_line()` calls. The Rust tests (`go_bad_field_count` and `rust_csv_read_record_unequal_fails` in `../../reference_corpora.rs`) explicitly verify that replay.
- `headers()` on empty input returns `Ok(None)` because no header row exists. `byte_headers()` in rust-csv returns a present zero-field record instead.
- Whitespace trimming trims both ends of a field. `TrimLeadingSpace` in Go trims only leading spaces. The Go `TrimSpace` case has no trailing spaces, so `manifest.json` marks it as a coincidental match rather than full equivalence.

Two cases (`OddQuotes` and `QuotedTrailingCRCR`) reject the input through different error names.
Both parsers reject those inputs, so we treat them as agreement rather than semantic differences.

## Format profiles

The `format_profiles` map in `manifest.json` gives the exact `FormatOptions` and `ParseOptions` setup for each profile name in `reference_corpora.rs`.
When a profile matches a built-in static format (`Csv`, `Semicolon`, `CommentedCsv`, `TrimmedCsv`), the test harness runs the case through that `StaticFormat` type.
It also runs the same case through the dynamic `FormatOptions` and `ParseOptions` path.
The `csv-trim-all` cases also run through `TrimmedCsv`.
`TrimmedCsv` trims only unquoted fields, and those inputs contain no quoted fields, so it produces the same result as `Whitespace::ALL`.
