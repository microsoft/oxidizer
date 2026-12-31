// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Persistent, source-bound record-offset indexes.
//!
//! [`CsvIndex`] holds record positions in memory. [`crate::index::create_path`]
//! and [`CsvIndexReader`] keep construction and lookup on disk. This lets them
//! index sources larger than RAM in constant memory.
//!
//! An index file is trusted input. Its checksums catch accidental damage,
//! not deliberate edits, so whoever can write an index chooses the format
//! and positions a parser uses. Default loading caps the limits an index stores
//! at [`crate::config::Limits::DEFAULT`], while [`CsvIndex::load_with_options`]
//! and [`CsvIndexReader::with_options`] require the expected format and cap
//! stored limits at the caller-supplied limits. Path-based index writers
//! ([`CsvIndex::save`], [`crate::index::create_path`], and
//! [`crate::index::generate_path`]) write to a temporary file and rename it
//! into place, so a failed write leaves the previous index file intact;
//! stream-based writers such as [`CsvIndex::save_to`] and
//! [`crate::index::create`] write directly to the caller's writer and cannot
//! roll back partial output.
//!
//! Direct disk seeks with [`CsvIndexReader::parser_at_path`] or
//! [`CsvIndexReader::parser_at_reader`] verify the source byte length against
//! the index header, not the source content digest. To confirm that a source
//! still matches the indexed bytes before seeking, call
//! [`CsvIndexReader::validate_reader`] (or [`CsvIndex::validate_source`] /
//! [`CsvIndex::validate_reader`] for in-memory indexes) on the same handle.
//!
//! ```
//! use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
//!
//! # let directory = tempfile::tempdir()?;
//! # let source = directory.path().join("data.csv");
//! # let index_path = directory.path().join("data.idx");
//! # std::fs::write(&source, b"value\n0\n1\n2\n3\n4\n")?;
//! coseva::index::create_path(&source, &index_path, IndexOptions::default())?;
//! let mut index = CsvIndexReader::open(&index_path)?;
//! let mut parser = index.parser_at_path(&source, 4)?;
//! let mut line = parser
//!     .next_line()?
//!     .ok_or_else(|| std::io::Error::other("expected indexed record"))?;
//! let record = line.record()?;
//! assert_eq!(record.index(), 4);
//! assert_eq!(record.get(0), Some(b"3".as_slice()));
//! # Ok::<(), Box<dyn core::error::Error>>(())
//! ```

mod block;
mod csv_index;
mod csv_index_reader;
mod entry_writer;
mod format;
mod generate;
mod index_options;
mod index_scan;
mod positions;
mod replacement;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod test_support;

#[doc(inline)]
pub use csv_index::BoundSource;
#[doc(inline)]
pub use csv_index::CsvIndex;
#[cfg(any(test, feature = "benchmarking"))]
pub(crate) use csv_index::benchmark_hash;
#[cfg(all(test, any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) use csv_index::benchmark_work_for_testing;
#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
pub(crate) use csv_index::{BenchmarkStitch, benchmark_build, benchmark_stitch, benchmark_stitch_input};
#[doc(inline)]
pub use csv_index::{create, create_path};
#[doc(inline)]
pub use csv_index_reader::{BoundReader, CsvIndexReader};
#[doc(inline)]
pub use generate::{generate, generate_path};
#[doc(inline)]
pub use index_options::IndexOptions;
