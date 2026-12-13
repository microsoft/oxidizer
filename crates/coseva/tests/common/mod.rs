// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(dead_code, reason = "each integration test binary uses a subset of helpers")]

pub(crate) mod differential;

use std::io::{self, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::encoding::{ByteRecordRef, DecodeRecord};
use coseva::format::CsvFormat;
use coseva::stream::ByteReader;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::{ByteRecord, Error, ErrorKind, Line, Location, Predicate, TextRecord};

pub(crate) const fn iterations(native: usize, interpreted: usize) -> usize {
    if cfg!(miri) { interpreted } else { native }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecordSnapshot {
    pub(crate) fields: Vec<Vec<u8>>,
    pub(crate) nulls: Vec<bool>,
    pub(crate) null_aware: bool,
}

impl From<&ByteRecord> for RecordSnapshot {
    fn from(record: &ByteRecord) -> Self {
        Self {
            fields: record.iter().map(<[u8]>::to_vec).collect(),
            nulls: (0..record.len()).map(|index| record.is_null(index) == Some(true)).collect(),
            null_aware: ByteRecordRef::new(record).is_null_aware(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ReadPath {
    Borrowed,
    Bytes,
    Text,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FrontEnd {
    Slice,
    Io(usize),
    IoConfigured,
    Push(usize),
}

pub(crate) type SnapshotOutcome = Result<Vec<RecordSnapshot>, (ErrorKind, Location)>;

fn snapshot_line(line: &mut Line<'_>, path: ReadPath, bytes: &mut ByteRecord, text: &mut TextRecord) -> Result<RecordSnapshot, Error> {
    match path {
        ReadPath::Borrowed => Ok(RecordSnapshot::from(&ByteRecord::from(&line.record()?))),
        ReadPath::Bytes => {
            line.read_byte_record_into(bytes)?;
            Ok(RecordSnapshot::from(&*bytes))
        }
        ReadPath::Text => {
            line.read_text_record_into(text)?;
            Ok(RecordSnapshot::from(&ByteRecord::from(&*text)))
        }
    }
}

pub(crate) fn parse_snapshots(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
    predicate: Option<&Predicate>,
) -> SnapshotOutcome {
    parse_snapshots_result(input, format, options, frontend, path, predicate).map_err(|error| (error.kind(), error.location()))
}

pub(crate) fn parse_rows(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
) -> Result<Vec<Vec<Vec<u8>>>, Error> {
    parse_snapshots_result(input, format, options, frontend, path, None).map(|rows| rows.into_iter().map(|row| row.fields).collect())
}

fn parse_snapshots_result(
    input: &[u8],
    format: FormatOptions,
    options: ParseOptions,
    frontend: FrontEnd,
    path: ReadPath,
    predicate: Option<&Predicate>,
) -> Result<Vec<RecordSnapshot>, Error> {
    let parse = || -> Result<Vec<RecordSnapshot>, Error> {
        let mut rows = Vec::new();
        let mut bytes = ByteRecord::new();
        let mut text = TextRecord::new();
        macro_rules! drain {
            ($parser:expr) => {
                while let Some(mut line) = if let Some(predicate) = predicate {
                    $parser.next_matching_line(predicate)?
                } else {
                    $parser.next_line()?
                } {
                    rows.push(snapshot_line(&mut line, path, &mut bytes, &mut text)?);
                }
            };
        }
        match frontend {
            FrontEnd::Slice => {
                let mut parser = SliceReader::with_options(input, format, options)?;
                drain!(parser);
            }
            FrontEnd::Io(_) | FrontEnd::IoConfigured => {
                let (buffer, options) = match frontend {
                    FrontEnd::Io(buffer) => (buffer, options.buffer_capacity(buffer)),
                    _ => (usize::MAX, options),
                };
                let mut parser = IoReader::with_options(FailingReader::new(input).max_chunk(buffer), format, options)?;
                drain!(parser);
            }
            FrontEnd::Push(size) => {
                let mut parser = ByteReader::with_options(format, options)?;
                for chunk in input.chunks(size) {
                    let mut items = parser.push(chunk)?;
                    drain!(items);
                }
                let mut items = parser.finish()?;
                drain!(items);
            }
        }
        Ok(rows)
    };
    parse()
}

pub(crate) fn assert_snapshot_parity(input: &[u8], format: FormatOptions, options: &ParseOptions) {
    let borrowed = parse_snapshots(input, format, options.clone(), FrontEnd::Slice, ReadPath::Borrowed, None);
    for path in [ReadPath::Borrowed, ReadPath::Bytes, ReadPath::Text] {
        let expected = parse_snapshots(input, format, options.clone(), FrontEnd::Slice, path, None);
        if !matches!(path, ReadPath::Text) || core::str::from_utf8(input).is_ok() {
            assert_eq!(expected, borrowed, "borrowed vs {path:?}: {input:?}/{format:?}/{options:?}");
        }
        for frontend in [FrontEnd::Io(1), FrontEnd::Io(64), FrontEnd::Push(1), FrontEnd::Push(64)] {
            assert_eq!(
                parse_snapshots(input, format, options.clone(), frontend, path, None),
                expected,
                "{frontend:?}/{path:?}: {input:?}/{format:?}/{options:?}",
            );
        }
    }
}

/// Parses every record as data.
pub(crate) fn unheaded(input: &(impl AsRef<[u8]> + ?Sized)) -> SliceReader<'_> {
    SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options")
}

/// Returns a unique test file path and removes it when the guard drops.
pub(crate) fn temp_file(tag: &str) -> TempFile {
    let directory = tempfile::Builder::new().prefix(tag).tempdir().expect("temporary directory");
    TempFile {
        path: directory.path().join("data.csv"),
        _directory: directory,
    }
}

/// Creates a unique test directory and removes it when the guard drops.
pub(crate) fn temp_dir(tag: &str) -> io::Result<TempDir> {
    Ok(TempDir {
        directory: tempfile::Builder::new().prefix(tag).tempdir()?,
    })
}

pub(crate) struct TempFile {
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl TempFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl std::ops::Deref for TempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.path()
    }
}

pub(crate) struct TempDir {
    directory: tempfile::TempDir,
}

impl TempDir {
    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.path()
    }
}

/// Parameterized read/seek failure injection for streaming parser and index tests.
#[derive(Debug)]
pub(crate) struct FailingReader {
    inner: Cursor<Vec<u8>>,
    read_calls: usize,
    seek_calls: usize,
    fail_after_bytes: Option<(usize, io::ErrorKind)>,
    fail_on_read: Option<(usize, io::ErrorKind)>,
    interrupt_on_read: Option<usize>,
    early_eof_on_read: Option<usize>,
    max_chunk: Option<usize>,
    overrun: bool,
    fail_all_reads: Option<io::ErrorKind>,
    fail_all_seeks: Option<io::ErrorKind>,
    fail_on_seek: Option<(usize, io::ErrorKind)>,
    seek_lie: Option<u64>,
}

impl FailingReader {
    pub(crate) fn new(data: impl Into<Vec<u8>>) -> Self {
        Self {
            inner: Cursor::new(data.into()),
            read_calls: 0,
            seek_calls: 0,
            fail_after_bytes: None,
            fail_on_read: None,
            interrupt_on_read: None,
            early_eof_on_read: None,
            max_chunk: None,
            overrun: false,
            fail_all_reads: None,
            fail_all_seeks: None,
            fail_on_seek: None,
            seek_lie: None,
        }
    }

    pub(crate) fn fail_after_bytes(mut self, bytes: usize, kind: io::ErrorKind) -> Self {
        self.fail_after_bytes = Some((bytes, kind));
        self
    }

    pub(crate) fn fail_on_read(mut self, call: usize, kind: io::ErrorKind) -> Self {
        self.fail_on_read = Some((call, kind));
        self
    }

    pub(crate) fn interrupt_on_read(mut self, call: usize) -> Self {
        self.interrupt_on_read = Some(call);
        self
    }

    pub(crate) fn early_eof_on_read(mut self, call: usize) -> Self {
        self.early_eof_on_read = Some(call);
        self
    }

    pub(crate) fn max_chunk(mut self, bytes: usize) -> Self {
        self.max_chunk = Some(bytes);
        self
    }

    pub(crate) fn overrun(mut self) -> Self {
        self.overrun = true;
        self
    }

    pub(crate) fn fail_all_reads(mut self, kind: io::ErrorKind) -> Self {
        self.fail_all_reads = Some(kind);
        self
    }

    pub(crate) fn fail_all_seeks(mut self, kind: io::ErrorKind) -> Self {
        self.fail_all_seeks = Some(kind);
        self
    }

    pub(crate) fn fail_on_seek(mut self, call: usize, kind: io::ErrorKind) -> Self {
        self.fail_on_seek = Some((call, kind));
        self
    }

    pub(crate) fn lie_on_seek(mut self, position: u64) -> Self {
        self.seek_lie = Some(position);
        self
    }
}

impl Read for FailingReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.overrun {
            return Ok(buf.len() + 1);
        }
        self.read_calls += 1;
        if let Some(kind) = self.fail_all_reads {
            return Err(io::Error::new(kind, "injected read failure"));
        }
        if self.interrupt_on_read.is_some_and(|call| call == self.read_calls) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "interrupted"));
        }
        if let Some((call, kind)) = self.fail_on_read
            && call == self.read_calls
        {
            return Err(io::Error::new(kind, "injected read failure"));
        }
        if self.early_eof_on_read.is_some_and(|call| call == self.read_calls) {
            return Ok(0);
        }
        let mut limit = buf.len();
        if let Some(max_chunk) = self.max_chunk {
            limit = limit.min(max_chunk);
        }
        if let Some((budget, kind)) = &mut self.fail_after_bytes {
            if *budget == 0 {
                return Err(io::Error::new(*kind, "injected read failure"));
            }
            limit = limit.min(*budget);
            let read = self.inner.read(&mut buf[..limit])?;
            *budget -= read;
            return Ok(read);
        }
        self.inner.read(&mut buf[..limit])
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.seek_calls += 1;
        if let Some(kind) = self.fail_all_seeks {
            return Err(io::Error::new(kind, "injected seek failure"));
        }
        if let Some((call, kind)) = self.fail_on_seek
            && call == self.seek_calls
        {
            return Err(io::Error::new(kind, "injected seek failure"));
        }
        let actual = self.inner.seek(pos)?;
        Ok(self.seek_lie.unwrap_or(actual))
    }
}

/// Parameterized write/flush failure injection with offered-byte and peak-buffer recording.
#[derive(Debug)]
pub(crate) struct FailingSink {
    inner: Cursor<Vec<u8>>,
    budget: Option<usize>,
    fail_kind: io::ErrorKind,
    flush_error: Option<io::ErrorKind>,
    flush_calls: usize,
    seek_calls: usize,
    fail_all_seeks: Option<io::ErrorKind>,
    fail_on_seek: Option<(usize, io::ErrorKind)>,
    peak: usize,
    total: usize,
}

impl Default for FailingSink {
    fn default() -> Self {
        Self {
            inner: Cursor::new(Vec::new()),
            budget: None,
            fail_kind: io::ErrorKind::Other,
            flush_error: None,
            flush_calls: 0,
            seek_calls: 0,
            fail_all_seeks: None,
            fail_on_seek: None,
            peak: 0,
            total: 0,
        }
    }
}

impl FailingSink {
    pub(crate) fn new() -> Self {
        Self {
            fail_kind: io::ErrorKind::Other,
            ..Self::default()
        }
    }

    pub(crate) fn with_bytes(bytes: Vec<u8>) -> Self {
        Self {
            inner: Cursor::new(bytes),
            fail_kind: io::ErrorKind::Other,
            ..Self::default()
        }
    }

    pub(crate) fn fail_after_bytes(mut self, bytes: usize, kind: io::ErrorKind) -> Self {
        self.budget = Some(bytes);
        self.fail_kind = kind;
        self
    }

    pub(crate) fn fail_flush(mut self, kind: io::ErrorKind) -> Self {
        self.flush_error = Some(kind);
        self
    }

    pub(crate) fn fail_all_seeks(mut self, kind: io::ErrorKind) -> Self {
        self.fail_all_seeks = Some(kind);
        self
    }

    pub(crate) fn fail_on_seek(mut self, call: usize, kind: io::ErrorKind) -> Self {
        self.fail_on_seek = Some((call, kind));
        self
    }

    /// Returns the bytes actually stored in the sink.
    pub(crate) fn bytes(&self) -> &[u8] {
        self.inner.get_ref()
    }

    /// Returns the largest buffer length offered to `Write::write`.
    pub(crate) fn peak(&self) -> usize {
        self.peak
    }

    /// Returns the sum of buffer lengths offered across all `Write::write` calls,
    /// including failed calls and retries.
    pub(crate) fn total(&self) -> usize {
        self.total
    }

    /// Returns how many times `Write::flush` was invoked on this sink.
    pub(crate) fn flush_calls(&self) -> usize {
        self.flush_calls
    }
}

/// A sink that observes a shared iterator-yield counter on every `Write::write`
/// call, letting streaming tests verify incremental input consumption
/// separately from maximum flush-chunk size checks.
pub(crate) struct ProgressSink<'a> {
    yielded: &'a std::cell::Cell<usize>,
    yielded_at_write: Vec<usize>,
    total_bytes: usize,
}

impl<'a> ProgressSink<'a> {
    pub(crate) fn new(yielded: &'a std::cell::Cell<usize>) -> Self {
        Self {
            yielded,
            yielded_at_write: Vec::new(),
            total_bytes: 0,
        }
    }

    /// Returns the snapshot of `yielded` recorded on each non-empty `Write::write`.
    pub(crate) fn yielded_at_writes(&self) -> &[usize] {
        &self.yielded_at_write
    }

    /// Returns total bytes written.
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

impl Write for ProgressSink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.is_empty() {
            self.yielded_at_write.push(self.yielded.get());
            self.total_bytes += buf.len();
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for FailingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.peak = self.peak.max(buf.len());
        self.total += buf.len();
        let allowed = self.budget.map_or(buf.len(), |budget| budget.min(buf.len()));
        if allowed == 0 && !buf.is_empty() {
            return Err(io::Error::new(self.fail_kind, "injected write failure"));
        }
        self.inner.write_all(&buf[..allowed])?;
        if let Some(budget) = &mut self.budget {
            *budget -= allowed;
        }
        Ok(allowed)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_calls += 1;
        if let Some(kind) = self.flush_error {
            Err(io::Error::new(kind, "injected flush failure"))
        } else {
            Ok(())
        }
    }
}

impl Read for FailingSink {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for FailingSink {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.seek_calls += 1;
        if let Some(kind) = self.fail_all_seeks {
            return Err(io::Error::new(kind, "injected seek failure"));
        }
        if let Some((call, kind)) = self.fail_on_seek
            && call == self.seek_calls
        {
            return Err(io::Error::new(kind, "injected seek failure"));
        }
        self.inner.seek(pos)
    }
}

pub(crate) fn collect_slice_rows<F: CsvFormat>(parser: &mut SliceReader<'_, F>) -> Result<Vec<Vec<Vec<u8>>>, String> {
    let mut out = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                let mut record = ByteRecord::new();
                line.read_byte_record_into(&mut record).map_err(|error| error.to_string())?;
                out.push(record.iter().map(<[u8]>::to_vec).collect());
            }
            Ok(None) => return Ok(out),
            Err(error) => return Err(error.to_string()),
        }
    }
}

pub(crate) fn collect_io_rows<R: Read, F: CsvFormat>(parser: &mut IoReader<R, F>) -> Result<Vec<Vec<Vec<u8>>>, String> {
    let mut out = Vec::new();
    loop {
        match parser.next_line() {
            Ok(Some(mut line)) => {
                let mut record = ByteRecord::new();
                line.read_byte_record_into(&mut record).map_err(|error| error.to_string())?;
                out.push(record.iter().map(<[u8]>::to_vec).collect());
            }
            Ok(None) => return Ok(out),
            Err(error) => return Err(error.to_string()),
        }
    }
}

pub(crate) fn collect_push_rows<F: CsvFormat>(mut parser: ByteReader<F>, input: &[u8]) -> Result<Vec<Vec<Vec<u8>>>, String> {
    let mut out = Vec::new();
    for bytes in input.chunks(7) {
        drain_push_rows(&mut parser, bytes, &mut out)?;
    }
    let mut items = parser.finish().map_err(|error| error.to_string())?;
    loop {
        match items.next_line() {
            Ok(Some(mut line)) => {
                let mut record = ByteRecord::new();
                line.read_byte_record_into(&mut record).map_err(|error| error.to_string())?;
                out.push(record.iter().map(<[u8]>::to_vec).collect());
            }
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(out)
}

/// Push one chunk and collect the records it completes.
pub(crate) fn drain_push_rows<F: CsvFormat>(parser: &mut ByteReader<F>, input: &[u8], out: &mut Vec<Vec<Vec<u8>>>) -> Result<(), String> {
    let mut items = parser.push(input).map_err(|error| error.to_string())?;
    loop {
        match items.next_line() {
            Ok(Some(mut line)) => {
                let mut record = ByteRecord::new();
                line.read_byte_record_into(&mut record).map_err(|error| error.to_string())?;
                out.push(record.iter().map(<[u8]>::to_vec).collect());
            }
            Ok(None) => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}
