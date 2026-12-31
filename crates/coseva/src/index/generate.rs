// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use core::cell::Cell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use same_file::is_same_file;
use xxhash_rust::xxh3::Xxh3;

use super::IndexOptions;
use super::csv_index_reader::CsvIndexReader;
use super::entry_writer::EntryWriter;
use super::format::{
    ENCODED_VALUE_MULTIPLE_RECORDS, ENCODED_VALUE_NO_RECORD, HASH_BYTES, IndexHeader, OUTPUT_LENGTH_OVERFLOW, WRITE_OVERRAN_BUFFER,
    encode_header, hash_bytes, require_empty_index, widen,
};
use super::replacement::{Replacement, destination_name, parent_directory, resolve_target};
use crate::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, Limits, ParseOptions, Quoting, ReadBom, RecordEnding, WriteBom,
};
use crate::encoding::CsvEncode;
use crate::engine::BOM;
use crate::format::{Csv, CsvFormat, Dynamic, same_format};
use crate::search::{find1_near, find2_near, find3_near, find4_near};
use crate::stream::{ByteReader, RecordCore};
use crate::{Error, ErrorKind, Location};

#[cfg(test)]
mod survivor_tests;

type CountedEncoder<F, T> = fn(&mut RecordCore<F>, &T) -> Result<(usize, u64), Error>;

#[cfg(test)]
std::thread_local! {
    static PARSER_BUILDS: Cell<usize> = const { Cell::new(0) };
    static RECORD_VALIDATIONS: Cell<usize> = const { Cell::new(0) };
    static NEWLINE_SCAN_BYTES: Cell<usize> = const { Cell::new(0) };
}

const fn should_flush_buffer(buffered: usize, threshold: usize) -> bool {
    buffered >= threshold
}

/// Encode records into `output` while streaming an index of them into
/// `index`.
///
/// Record positions are known at write time. The generator tests each encoded
/// record before committing it. Stored parser limits and parser-visible record
/// boundaries match a later [`CsvIndex::build`] without rereading the output or
/// holding the document in memory.
///
/// Generation writes both the document and the index incrementally, so it holds
/// neither in memory. The resulting index matches byte-for-byte what
/// [`CsvIndex::build`] produces from the generated document.
///
/// When [`EmitOptions::headers`] is set, generation writes a header record
/// first and indexes it as record zero just like [`CsvIndex::build`].
///
/// [`CsvIndex::build`]: crate::index::CsvIndex::build
///
/// `index` must be empty and support overwriting bytes after a seek, such as
/// a new `Cursor<Vec<u8>>` or a truncated file opened without append mode.
/// Generation overwrites `index` from offset 0 and rejects a non-empty `index`
/// before writing to `output`. On success, `index` holds the complete index and
/// sits at its end. On failure, the contents of `index` are unspecified.
///
/// The recorded offsets, source length, and source hash cover exactly the bytes
/// emitted into `output` by this call, starting at offset 0 of that stream. For
/// a whole-destination index, pass an empty or truncated sink positioned at the
/// beginning. When appending into a larger destination, expose only the
/// generated segment as a source whose offsets start at zero. Deriving
/// [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// ```
/// use std::io::Cursor;
///
/// use coseva::config::EmitOptions;
/// # #[cfg(feature = "derive")] {
/// use coseva::encoding::CsvEncode;
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     population: u32,
/// }
///
/// let cities = [
///     City {
///         name: "Boston",
///         population: 650_706,
///     },
///     City {
///         name: "Denver",
///         population: 715_522,
///     },
/// ];
///
/// let mut output = Vec::new();
/// let mut reader = coseva::index::generate(
///     &mut output,
///     Cursor::new(Vec::new()),
///     cities,
///     IndexOptions::default(),
///     EmitOptions::new(),
/// )?;
/// assert_eq!(reader.len(), 3);
///
/// // Jump straight to record 2 (the second data row) and confirm it's the right one.
/// let mut parser = reader.parser_at_reader(Cursor::new(&output), 2)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
/// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
/// # }
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Borrowing the writers
///
/// This function takes `output` and `index` by value, and the returned reader
/// returns `index` through [`CsvIndexReader::into_inner`]. A caller that must
/// keep either can pass `&mut writer`, because `&mut W` implements [`Write`]
/// and [`Seek`] wherever `W` does.
///
/// # Errors
///
/// Returns a configuration error (including a non-empty `index`), the
/// first typed encoding or field-count error, or an error writing either
/// the document or the index.
pub fn generate<W, X, T, I>(output: W, index: X, values: I, options: IndexOptions, encode: EmitOptions) -> Result<CsvIndexReader<X>, Error>
where
    W: Write,
    X: Read + Write + Seek,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    options.format.validate()?;
    let format = options.format.write_bom(WriteBom::Omit);
    if format == FormatOptions::CSV {
        generate_with_emitter(
            output,
            index,
            values,
            options,
            encode,
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the format was validated above; omitting an output BOM preserves validity, and an empty buffer needs no existing-record validation")]
            RecordCore::<Csv>::build(Vec::new(), format, encode)?,
        )
    } else {
        generate_with_emitter(
            output,
            index,
            values,
            options,
            encode,
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the format was validated above; omitting an output BOM preserves validity, and an empty buffer needs no existing-record validation")]
            RecordCore::<Dynamic>::build(Vec::new(), format, encode)?,
        )
    }
}

/// Output target for contextual generation I/O errors.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GenerateTarget {
    Source,
    Index,
}

impl core::fmt::Display for GenerateTarget {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Source => f.write_str("source CSV"),
            Self::Index => f.write_str("index"),
        }
    }
}

#[derive(Debug)]
struct GenerateIoError {
    target: GenerateTarget,
    cause: io::Error,
}

impl core::fmt::Display for GenerateIoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{} output I/O error: {}", self.target, self.cause)
    }
}

impl std::error::Error for GenerateIoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

#[cold]
#[inline(never)]
fn source_io_error(cause: io::Error) -> Error {
    let kind = cause.kind();
    Error::io(
        io::Error::new(
            kind,
            GenerateIoError {
                target: GenerateTarget::Source,
                cause,
            },
        ),
        Location::UNKNOWN,
    )
}

#[cold]
#[inline(never)]
fn map_target_io_error(error: Error, target: GenerateTarget) -> Error {
    error.map_io(|cause| {
        let kind = cause.kind();
        io::Error::new(kind, GenerateIoError { target, cause })
    })
}

#[cold]
#[inline(never)]
fn map_source_io_error(error: Error) -> Error {
    map_target_io_error(error, GenerateTarget::Source)
}

#[cold]
#[inline(never)]
fn map_index_io_error(error: Error) -> Error {
    map_target_io_error(error, GenerateTarget::Index)
}

/// Parser-visible positioning and total newline count of one validated record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ValidatedRecord {
    /// Byte offset within the raw encoded record where the parser-visible
    /// record actually begins (non-zero when leading comments or skipped blank
    /// lines precede it).
    start_offset: usize,
    /// Number of line feeds preceding the parser-visible record within the raw
    /// encoded record.
    leading_newlines: u64,
    /// Total number of line feeds across the entire raw encoded record.
    total_newlines: u64,
}

impl ValidatedRecord {
    const fn plain(total_newlines: u64) -> Self {
        Self {
            start_offset: 0,
            leading_newlines: 0,
            total_newlines,
        }
    }
}

fn generate_with_emitter<W, X, T, I, F>(
    output: W,
    index: X,
    values: I,
    options: IndexOptions,
    encode: EmitOptions,
    mut core: RecordCore<F>,
) -> Result<CsvIndexReader<X>, Error>
where
    W: Write,
    X: Read + Write + Seek,
    T: CsvEncode,
    I: IntoIterator<Item = T>,
    F: CsvFormat,
{
    let mut index = index;
    require_empty_index(&mut index).map_err(map_index_io_error)?;
    EntryWriter::with_stack(index, |mut entries| {
        let mut sink = HashingWriter::new(output);
        let format = options.format.write_bom(WriteBom::Omit);
        let threshold = encode.chunk_size();
        let mut validator = None;
        let fast = FastValidator::for_format(format);

        let mut newlines: u64 = 0;
        let mut flushed = sink.len;

        if encode.writes_headers() {
            core.encode_header::<T>()?;
            let (offset, validated) = validate_first_record(&mut sink, options, core.buffer(), fast.as_ref(), &mut validator)?;
            flushed = sink.len;
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "this is the first entry: count increments from zero, its pending block cannot fill, and no index write or flush is attempted")]
            record_entry(&mut entries, offset, &mut newlines, validated).map_err(map_index_io_error)?;
        }

        for value in values {
            let start = core.len();
            let emit: CountedEncoder<F, T> = const {
                if matches!(F::OPTIONS, Some(options) if same_format(options, FormatOptions::CSV)) {
                    RecordCore::encode_counted
                } else {
                    |core, value| {
                        core.encode(value)?;
                        Ok((0, 0))
                    }
                }
            };
            let (emitted_fields, emitted_newlines) = emit(&mut core, &value)?;
            let record = &core.buffer()[start..];
            let (offset, validated) = if entries.count() == 0 {
                let first = validate_first_record(&mut sink, options, record, fast.as_ref(), &mut validator)?;
                flushed = sink.len;
                first
            } else {
                buffer_offset(flushed, start).and_then(|offset| {
                    let validated = if F::OPTIONS == Some(FormatOptions::CSV)
                    && record.len() <= options.limits.max_record_bytes
                    // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "a prior parser-visible record passed the same limits, so max_fields is at least one; max(0) and max(1) have the same eligibility")]
                    && emitted_fields.max(1) <= options.limits.max_fields
                    && record.len() - 1 <= options.limits.max_field_bytes
                    {
                        // The static emitter frames exactly one record and counts
                        // its fields. No field can exceed the whole record prefix.
                        ValidatedRecord::plain(emitted_newlines)
                    } else {
                        validate_record(fast.as_ref(), &mut validator, record, format, options.limits)?
                    };
                    let visible_offset = add_visible_offset(offset, validated.start_offset)?;
                    Ok((visible_offset, validated))
                })?
            };
            record_entry(&mut entries, offset, &mut newlines, validated).map_err(map_index_io_error)?;
            if should_flush_buffer(core.len(), threshold.get()) {
                sink.write_all(core.buffer()).map_err(source_io_error)?;
                flushed = sink.len;
                core.clear();
            }
        }

        let (source_len, source_hash) = sink.finish_with_tail(core.buffer()).map_err(source_io_error)?;
        let count = entries.count();
        let header_bytes = encode_header(source_len, source_hash, options.format, options.limits, count);
        let (index, layout, header_checksum) = entries.finish_with_meta(&header_bytes).map_err(map_index_io_error)?;
        let header = IndexHeader {
            source_len,
            source_hash,
            format: options.format,
            limits: options.limits,
            count,
        };
        Ok(CsvIndexReader::from_trusted(index, header, layout, header_checksum))
    })
}

fn buffer_offset(flushed: u64, start: usize) -> Result<u64, Error> {
    flushed
        .checked_add(widen(start))
        .ok_or_else(|| Error::detailed(ErrorKind::Encode, OUTPUT_LENGTH_OVERFLOW))
}

/// Generate a CSV file and its index together in constant memory.
///
/// See [`crate::index::generate`]. This entry point produces a file larger than
/// memory that is randomly addressable once `generate_path` returns `Ok`;
/// callers can rely on a matching CSV and index pair only after a successful
/// return. Like [`CsvIndex::save`], it stages both the source file and the
/// index beside their target paths and renames them into place only after
/// writing finishes.
///
/// Opening `source_path` follows symbolic links. Generation does not replace
/// the CSV and index as a pair. Lock both paths externally to prevent
/// concurrent access.
/// The two paths must name distinct files, including through links. Deriving
/// [`CsvEncode`] as shown below requires the `derive` Cargo feature.
///
/// [`CsvIndex::save`]: crate::index::CsvIndex::save
///
/// ```
/// use coseva::config::EmitOptions;
/// # #[cfg(feature = "derive")] {
/// use coseva::encoding::CsvEncode;
/// use coseva::index::{CsvIndex, IndexOptions};
///
/// #[derive(CsvEncode)]
/// struct City {
///     name: &'static str,
///     population: u32,
/// }
///
/// let cities = [
///     City {
///         name: "Boston",
///         population: 650_706,
///     },
///     City {
///         name: "Denver",
///         population: 715_522,
///     },
/// ];
///
/// let directory = tempfile::tempdir()?;
/// let source_path = directory.path().join("cities.csv");
/// let index_path = directory.path().join("cities.idx");
///
/// let mut reader = coseva::index::generate_path(
///     &source_path,
///     &index_path,
///     cities,
///     IndexOptions::default(),
///     EmitOptions::new(),
/// )?;
/// assert_eq!(reader.len(), 3);
///
/// // Jump straight to record 2 (the second data row) and confirm it's the right one.
/// let mut parser = reader.parser_at_path(&source_path, 2)?;
/// let mut line = parser
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected record 2"))?;
/// assert_eq!(line.record()?.get_str(0)?, Some("Denver"));
///
/// # }
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// # Errors
///
/// Returns a configuration error, an error when either file cannot be
/// created, or the first typed encoding, field-count, or I/O error.
///
/// Both `source_path` and `index_path` are staged through temporary files in
/// their respective target directories, synced, and validated before either
/// destination is replaced, so any configuration, encoding, generation, sync,
/// or pre-commit validation error (such as aliased destinations or a destination
/// naming an existing directory) leaves preexisting files unchanged.
///
/// Because file systems do not provide an atomic two-file rename, `source_path`
/// is committed first and `index_path` second. If committing `index_path`
/// fails after `source_path` has been committed (for example due to a
/// concurrent file system change or I/O error during the second rename),
/// `source_path` may already contain the newly generated CSV while
/// `index_path` remains unchanged.
pub fn generate_path<T, I>(
    source_path: impl AsRef<Path>,
    index_path: impl AsRef<Path>,
    values: I,
    options: IndexOptions,
    encode: EmitOptions,
) -> Result<CsvIndexReader<File>, Error>
where
    T: CsvEncode,
    I: IntoIterator<Item = T>,
{
    generate_path_with(
        source_path.as_ref(),
        index_path.as_ref(),
        values,
        options,
        encode,
        File::sync_all,
        |from, to| fs::rename(from, to),
    )
}

fn generate_path_with<T: CsvEncode>(
    source_path: &Path,
    index_path: &Path,
    values: impl IntoIterator<Item = T>,
    options: IndexOptions,
    encode: EmitOptions,
    mut sync: impl FnMut(&File) -> io::Result<()>,
    mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<CsvIndexReader<File>, Error> {
    options.format.validate()?;
    let bound = bind_distinct_destinations(source_path, index_path)?;
    let (source_directory, source_name) = resolve_target(&bound.source).map_err(source_io_error)?;
    let mut source_replacement = Replacement::begin_in(&source_directory, source_name).map_err(map_source_io_error)?;
    let mut replacement = Replacement::begin_in(&bound.index_directory, &bound.index_name).map_err(map_index_io_error)?;
    let reader = generate(source_replacement.file_mut(), replacement.file_mut(), values, options, encode)?.with_reader(());
    // Iterating values can expose aliases or directory targets at the bound
    // destinations; recheck before replacing either file, and recheck aliasing
    // after committing the source so newly created case-insensitive aliases
    // are detected before the index commit can overwrite the CSV.
    ensure_distinct_resolved(&bound.source, &bound.index_resolved)?;
    ensure_not_directory(&bound.source).map_err(map_source_io_error)?;
    ensure_not_directory(&bound.index_resolved).map_err(map_index_io_error)?;
    let source_replacement = source_replacement.sync_with(&mut sync).map_err(map_source_io_error)?;
    let replacement = replacement.sync_with(sync).map_err(map_index_io_error)?;
    source_replacement.rename_with(&mut rename).map_err(map_source_io_error)?;
    ensure_distinct_resolved(&bound.source, &bound.index_resolved)?;
    let file = replacement.rename_with(rename).map_err(map_index_io_error)?;
    Ok(reader.with_reader(file))
}

fn ensure_not_directory(path: &Path) -> Result<(), Error> {
    if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(Error::io(
            io::Error::new(io::ErrorKind::IsADirectory, "destination path names an existing directory"),
            Location::UNKNOWN,
        ));
    }
    Ok(())
}

pub(super) struct BoundDestinations {
    pub(super) source: PathBuf,
    pub(super) index_directory: PathBuf,
    pub(super) index_name: OsString,
    pub(super) index_resolved: PathBuf,
}

pub(super) fn bind_distinct_destinations(source: &Path, index: &Path) -> Result<BoundDestinations, Error> {
    let source = resolved_destination(source)?;
    let (index_directory, index_name) = resolve_target(index)?;
    let index_resolved = resolved_destination(&index_directory.join(index_name))?;
    ensure_distinct_resolved(&source, &index_resolved)?;
    Ok(BoundDestinations {
        source,
        index_directory,
        index_name: index_name.to_os_string(),
        index_resolved,
    })
}

fn ensure_distinct_resolved(source: &Path, index: &Path) -> Result<(), Error> {
    let same = source == index || allow_missing(is_same_file(source, index))?.unwrap_or(false);
    if same {
        return Err(Error::detailed(
            ErrorKind::Configuration,
            "source and index paths must name distinct files",
        ));
    }
    Ok(())
}

fn resolved_destination(path: &Path) -> io::Result<PathBuf> {
    resolved_destination_with(path, &mut |path| fs::canonicalize(path), &mut |path| fs::read_link(path))
}

fn resolved_destination_with(
    path: &Path,
    canonicalize: &mut impl FnMut(&Path) -> io::Result<PathBuf>,
    read_link: &mut impl FnMut(&Path) -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    let name = destination_name(path).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a destination path must name a file"))?;
    if let Some(path) = allow_missing(canonicalize(path))? {
        return Ok(path);
    }
    let parent = parent_directory(path);
    if let Some(target) = allow_missing(read_link(path))? {
        return resolved_destination_with(&parent.join(target), canonicalize, read_link);
    }
    Ok(canonicalize(parent)?.join(name))
}

fn allow_missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn validate_first_record<W: Write>(
    sink: &mut HashingWriter<W>,
    options: IndexOptions,
    record: &[u8],
    fast: Option<&FastValidator>,
    validator: &mut Option<RecordValidator>,
) -> Result<(u64, ValidatedRecord), Error> {
    let format = options.format.write_bom(WriteBom::Omit);
    let emits_bom = options.format.emits_bom();
    let after_bom = if emits_bom { Some(record) } else { record.strip_prefix(BOM) };
    let (offset, input) = match (after_bom, format.read_bom) {
        (Some(_), ReadBom::Reject) => {
            return Err(Error::new(ErrorKind::RejectedBom, Location::START));
        }
        (Some(input), ReadBom::Detect) => (widen(BOM.len()), input),
        _ => (0, record),
    };
    let validated = if emits_bom && format.read_bom == ReadBom::Preserve {
        let input = [BOM, input].concat();
        validate_record(None, validator, &input, format, options.limits)?
    } else {
        validate_record(fast, validator, input, format, options.limits)?
    };
    if emits_bom {
        sink.write_all(BOM).map_err(source_io_error)?;
    }
    Ok((offset + widen(validated.start_offset), validated))
}

#[inline]
fn add_visible_offset(offset: u64, start_offset: usize) -> Result<u64, Error> {
    offset
        .checked_add(widen(start_offset))
        .ok_or_else(|| Error::detailed(ErrorKind::Encode, OUTPUT_LENGTH_OVERFLOW))
}

/// Test one record with [`FastValidator`] when possible, or fall back to
/// [`RecordValidator`].
///
/// [`crate::index::generate`] computes [`FastValidator::for_format`] once per
/// call, not per record. [`FastValidator::for_format`] returns `None` up front
/// when byte scanning cannot decide record boundaries for that format, such as
/// [`Quoting::Raw`](crate::config::Quoting::Raw). [`FastValidator::validate`]
/// never reparses bytes; for a specific record that scanning cannot settle
/// alone, it returns `Ok(None)`. [`RecordValidator`] handles both fallback
/// cases.
fn validate_record(
    fast: Option<&FastValidator>,
    validator: &mut Option<RecordValidator>,
    record: &[u8],
    format: FormatOptions,
    limits: Limits,
) -> Result<ValidatedRecord, Error> {
    let fast_result = match fast {
        Some(fast) => fast.validate(record, limits)?,
        None => None,
    };
    if let Some(newlines) = fast_result {
        return Ok(ValidatedRecord::plain(newlines));
    }
    let validator = match validator {
        Some(validator) => validator,
        slot @ None => slot.insert(RecordValidator::new(format, limits)?),
    };
    validator.validate_and_count_newlines(record)
}

/// Reused per-record tester for [`crate::index::generate`].
///
/// When parser validation is required, this type resets and reuses one
/// [`ByteReader`](crate::stream::ByteReader) and its buffers across records for
/// the whole [`crate::index::generate`] call, avoiding per-record parser setup
/// and buffer allocation.
///
/// This type pins `field_count` to [`FieldCount::MatchFirst`] instead of the
/// field-count policy of the caller. Each test sees only one record, so
/// `MatchFirst` and `Flexible` behave identically here. `MatchFirst` also
/// disables the specialized whole-record fast path of the engine. Forcing the
/// general path tests every record against the limits of the caller, just like
/// [`CsvIndex::build`].
///
/// [`FastValidator`] handles almost all records at a fraction of the cost.
/// Generation reaches this fallback only when [`FastValidator::for_format`]
/// declines a format up front or when a scan cannot settle one record. Declined
/// formats include multi-byte dialects and
/// [`Quoting::Raw`](crate::config::Quoting::Raw), whose output can be
/// structurally ambiguous.
struct RecordValidator {
    format: FormatOptions,
    limits: Limits,
    fast_raw: Option<FastValidator>,
    parser: Option<ByteReader<Dynamic>>,
}

impl RecordValidator {
    fn new(format: FormatOptions, limits: Limits) -> Result<Self, Error> {
        // `Quoting::Necessary` only selects the conservative fast scanner for
        // already-emitted bytes without modifying them. Raw output with a
        // configured comment byte must still fall back to the parser because
        // `Engine::skip_comments` may discard a line starting with that byte.
        let fast_raw = if format.quoting == Quoting::Raw && format.dialect.comment.is_none() {
            FastValidator::for_format(format.quoting(Quoting::Necessary))
        } else {
            None
        };
        let parser = if fast_raw.is_some() {
            format.read_bom(ReadBom::Preserve).validate()?;
            None
        } else {
            Some(Self::build_parser(format, limits)?)
        };
        Ok(Self {
            format,
            limits,
            fast_raw,
            parser,
        })
    }

    fn build_parser(format: FormatOptions, limits: Limits) -> Result<ByteReader<Dynamic>, Error> {
        #[cfg(test)]
        PARSER_BUILDS.set(PARSER_BUILDS.get() + 1);
        ByteReader::with_options(
            format.read_bom(ReadBom::Preserve),
            ParseOptions::new()
                .headers(Headers::None)
                .limits(limits)
                .field_count(FieldCount::MatchFirst),
        )
    }

    fn validate_and_count_newlines(&mut self, record: &[u8]) -> Result<ValidatedRecord, Error> {
        if let Some(fast) = &self.fast_raw
            && let Some(newlines) = fast.validate(record, self.limits)?
        {
            return Ok(ValidatedRecord::plain(newlines));
        }
        let (start_offset, leading_newlines) = self.validate_with_parser(record)?;
        Ok(ValidatedRecord {
            start_offset,
            leading_newlines,
            total_newlines: count_newlines(record),
        })
    }

    /// Make sure that `record` is one parser-visible record within the
    /// configured limits without allocating a new parser.
    ///
    /// This matches the result of a fresh parser over `record` alone.
    #[cfg(test)]
    fn validate(&mut self, record: &[u8]) -> Result<(), Error> {
        self.validate_and_count_newlines(record).map(|_| ())
    }

    fn validate_with_parser(&mut self, record: &[u8]) -> Result<(usize, u64), Error> {
        let mut parser = match self.parser.take() {
            Some(mut parser) => {
                // #[gamma::skip(stmt.delete_call, reason = "stored parsers already came from into_reset_reader or the explicit reset in the multiple-record error branch")]
                parser.reset();
                parser
            }
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "successful construction validated this exact preserved-BOM format; the fixed headerless MatchFirst parser options and limits are unchanged")]
            None => Self::build_parser(self.format, self.limits)?,
        };
        let mut count = 0usize;
        let mut visible_start = (0usize, 0u64);
        {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "a reset parser has no active operation, cancellation or failure; push only checks those states and does not parse the supplied bytes")]
            let mut items = parser.push(record)?;
            while let Some(mut line) = items.next_line()? {
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "non-EOF advancement materialized this record before yielding it; immediate record access reuses its valid spans and cannot discover another parse or limit error")]
                line.record()?;
                count += 1;
                if count == 1 {
                    let (byte, line_no) = line.locate()?;
                    visible_start = (byte, line_no.saturating_sub(1));
                } else {
                    break;
                }
            }
        }
        if count > 1 {
            // #[gamma::skip(stmt.delete_call, reason = "the next reuse resets the stored parser before pushing another independent record")]
            parser.reset();
            self.parser = Some(parser);
            return Err(Error::detailed(ErrorKind::Encode, ENCODED_VALUE_MULTIPLE_RECORDS));
        }
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "the pushed operation was fully drained with every record materialized successfully; the early multi-record exit returned above, so no failure or cancellation can reach finish")]
        let mut tail = parser.finish()?;
        let result = (|| {
            while let Some(mut line) = {
                // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "at EOF positioning is lazy and headers are settled; all earlier records were materialized, and the first tail materialization error returns immediately below")]
                tail.next_line()?
            } {
                line.record()?;
                count += 1;
                if count == 1 {
                    let (byte, line_no) = line.locate()?;
                    visible_start = (byte, line_no.saturating_sub(1));
                } else {
                    return Err(Error::detailed(ErrorKind::Encode, ENCODED_VALUE_MULTIPLE_RECORDS));
                }
            }
            if count == 0 {
                return Err(Error::detailed(ErrorKind::Encode, ENCODED_VALUE_NO_RECORD));
            }
            Ok(visible_start)
        })();
        self.parser = tail.into_reset_reader();
        result
    }
}

/// Structural byte that ended a scanned field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FieldEnd {
    /// The field ended at a delimiter at this content-relative offset. The next
    /// field starts right after it.
    Delimiter(usize),
    /// The field ran to the end of the record content. Nothing follows.
    Record,
}

/// Rule that tells a closing quote apart from an escaped quote.
///
/// This mirrors the two quoted-escape styles in
/// [`emit::write_quoted`](crate::emit::write_quoted).
#[derive(Clone, Copy)]
enum FrameEscape {
    /// [`Escape::DoubleQuote`]: a literal quote is written twice.
    Doubled,
    /// [`Escape::Backslash`]: a literal quote or the escape byte itself is
    /// written after this byte.
    Backslash(u8),
}

/// The two mutually exclusive families that [`FastValidator`] scans.
///
/// These match the two field writers in `emit.rs`.
#[derive(Clone, Copy)]
enum FastMode {
    /// [`Quoting::Necessary`], [`Quoting::NonNumeric`], [`Quoting::Always`], or
    /// [`Quoting::Never`] paired with [`Escape::DoubleQuote`] or
    /// [`Escape::Backslash`].
    ///
    /// A field either opens with the quote byte or stays unquoted. By
    /// construction of `needs_quotes` and `needs_csv_quotes`, an unquoted
    /// field holds no delimiter, quote, record ending byte, or bare `\r` in a
    /// newline dialect.
    Framed(FrameEscape),
    /// [`Escape::Mysql`] or [`Escape::Unquoted`], always paired with
    /// [`Quoting::Never`].
    ///
    /// Nothing is ever quoted. The emitter escapes every structural byte and
    /// the escape byte itself, so a bare delimiter always marks a true field
    /// boundary.
    Escaped(u8),
}

/// Checks record boundaries and configured [`Limits`] without reparsing.
///
/// [`RecordValidator`] removed per-record allocation, but it still walked every
/// byte through the general parsing engine. That parsing pass was the main
/// remaining cost of `generate`. Most formats do not need a full parse. A
/// framed field is either quoted or free of structural bytes because the
/// emitter ran `needs_quotes` or `needs_csv_quotes`. An escaped-unquoted field
/// escapes every structural byte individually.
///
/// [`FastMode::Framed`] and [`FastMode::Escaped`] scan those two shapes
/// directly. This scanner never decodes field values, so it skips unescaping,
/// NULL handling, and trimming. It only agrees with the parser on field
/// boundaries and [`Limits`], which depend only on raw bytes.
///
/// This scanner is conservative by design. If a record holds anything outside
/// the emitter contract, [`Self::validate`] returns `Ok(None)` instead of
/// guessing. Examples include an unterminated quote, a dangling escape, or an
/// unexpected structural byte. The caller then falls back to
/// [`RecordValidator`] to reparse the record. Every accepted record is proven
/// valid rather than assumed valid.
///
/// The scanner finds every field boundary with
/// [`find1_near`], [`find2_near`], [`find3_near`], and [`find4_near`]. These
/// are the same SIMD-accelerated searches that `borrowed_parser.rs` uses when
/// reading a stored source. Benchmarks in `benches/index.rs` showed that
/// calling `find*_near` directly beats a scalar prefix on short fields.
struct FastValidator {
    delimiter: u8,
    quote: u8,
    /// [`RecordEnding::byte`](crate::config::RecordEnding::byte): `\n` for
    /// [`RecordEnding::Newline`](crate::config::RecordEnding::Newline) and
    /// [`RecordEnding::CrLf`](crate::config::RecordEnding::CrLf), or the
    /// configured byte otherwise.
    terminator: u8,
    /// Whether the terminator is `\r\n` rather than one byte.
    crlf: bool,
    /// Whether a bare `\r` outside a quoted field is itself structural, as it
    /// is for [`RecordEnding::Newline`] and [`RecordEnding::CrLf`].
    newline: bool,
    /// Whether [`BlankRecords::Skip`] makes a zero-content record ambiguous.
    blank_skip: bool,
    mode: FastMode,
}

impl FastValidator {
    /// Build a scanner for `format`, or return `None` when [`RecordValidator`]
    /// must handle every record.
    ///
    /// This declines [`Quoting::Raw`], because raw output has no escaping and
    /// can be structurally ambiguous. It also declines multi-byte dialects,
    /// because fast paths in this crate use single-byte matching. For
    /// [`FastMode::Framed`], it declines any [`Syntax`](crate::config::Syntax)
    /// that disables quote syntax on read, such as
    /// [`Recovery::NONE`](crate::config::Recovery::NONE). Framed scanning
    /// depends on the parser treating a leading quote byte the same way.
    fn for_format(format: FormatOptions) -> Option<Self> {
        if format.quoting == Quoting::Raw || format.dialect.multibyte() || format.skip_initial_space {
            return None;
        }
        let dialect = format.dialect;
        let mode = if let Some(escape) = dialect.escape.unquoted_byte() {
            FastMode::Escaped(escape)
        } else {
            if !format.syntax.quoting_enabled() {
                return None;
            }
            let escape = match dialect.escape {
                Escape::Backslash(escape) => FrameEscape::Backslash(escape),
                _ => FrameEscape::Doubled,
            };
            FastMode::Framed(escape)
        };
        Some(Self {
            delimiter: dialect.delimiter,
            quote: dialect.quote,
            terminator: dialect.record_ending.byte(),
            crlf: dialect.record_ending == RecordEnding::CrLf,
            newline: matches!(dialect.record_ending, RecordEnding::Newline | RecordEnding::CrLf),
            blank_skip: format.blank_records == BlankRecords::Skip,
            mode,
        })
    }

    /// Test by byte scanning that `record` is one parser-visible record within
    /// `limits`.
    ///
    /// `record` must include its terminator. Returns `Ok(Some(_))` with the
    /// line-feed count when all fields fit `limits`. Returns `Ok(None)` when
    /// the record contains bytes that this scanner cannot settle (see
    /// [`FastValidator`]). Returns `Err` when the record violates `limits` or
    /// disappears as a blank line.
    fn validate(&self, record: &[u8], limits: Limits) -> Result<Option<u64>, Error> {
        #[cfg(test)]
        RECORD_VALIDATIONS.set(RECORD_VALIDATIONS.get() + 1);
        let terminator_len = if self.crlf { 2 } else { 1 };
        let Some(content_len) = record.len().checked_sub(terminator_len) else {
            return Ok(None);
        };
        let (content, terminator) = record.split_at(content_len);
        let terminator_matches = if self.crlf {
            terminator == b"\r\n"
        } else {
            terminator == [self.terminator]
        };
        if !terminator_matches {
            return Ok(None);
        }
        // #[gamma::skip(logical.or_remove_left, tag = "equivalent", reason = "crlf is set only for RecordEnding::CrLf, whose terminator byte is always LF")]
        let mut newlines = u64::from(self.crlf || self.terminator == b'\n');

        // A blank-skipping format never turns this record into one the
        // caller can address: a fresh parser would skip straight past it
        // looking for the next one, exactly as `RecordValidator` already
        // reports for it below. This is checked before the record-size limit
        // because a parser's own blank-line skip runs unconditionally,
        // before any limit is ever consulted.
        if content_len == 0 && self.blank_skip {
            return Err(Error::detailed(ErrorKind::Encode, ENCODED_VALUE_NO_RECORD));
        }
        if record.len() > limits.max_record_bytes {
            return Err(Error::new(
                ErrorKind::RecordTooLarge {
                    limit: limits.max_record_bytes,
                },
                Location::UNKNOWN,
            ));
        }
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "after blank skipping, the general loop scans one empty field: it returns the same line count or the same zero-field-limit error without allocating")]
        if content_len == 0 {
            return if limits.max_fields == 0 {
                // `BlankRecords::Preserve` reads a zero-content record back as
                // one empty field, so a caller who allows no fields at all
                // cannot accept even this one.
                Err(Error::new(ErrorKind::TooManyFields { limit: 0 }, Location::UNKNOWN))
            } else {
                Ok(Some(newlines))
            };
        }

        let mut field_count: usize = 0;
        let mut pos = 0;
        loop {
            if field_count == limits.max_fields {
                return Err(Error::new(ErrorKind::TooManyFields { limit: limits.max_fields }, Location::UNKNOWN));
            }
            field_count += 1;
            let Some((field_bytes, end, field_newlines)) = self.scan_field(content, pos) else {
                return Ok(None);
            };
            newlines += field_newlines;
            if field_bytes > limits.max_field_bytes {
                return Err(Error::new(
                    ErrorKind::FieldTooLarge {
                        limit: limits.max_field_bytes,
                    },
                    Location::UNKNOWN,
                ));
            }
            match end {
                FieldEnd::Record => return Ok(Some(newlines)),
                FieldEnd::Delimiter(at) => {
                    newlines += u64::from(self.delimiter == b'\n');
                    pos = at + 1;
                }
            }
        }
    }

    /// Scan one field starting at `pos` in `content`.
    ///
    /// Returns its raw byte span for [`Limits::max_field_bytes`] and where it
    /// ended.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "measured: forcing this into `validate`'s loop, alongside `scan_unquoted_field`, saved 1.5%-4.2% across `benches/index.rs`'s `generate`, `generate_narrow`, `generate_wide` and `generate_long` cases; the same hint on `scan_quoted_field`, `scan_escaped_field` or `validate` itself measured worse, so it is not applied there"
    )]
    fn scan_field(&self, content: &[u8], pos: usize) -> Option<(usize, FieldEnd, u64)> {
        match self.mode {
            FastMode::Framed(escape) if content.get(pos) == Some(&self.quote) => self.scan_quoted_field(content, pos, escape),
            FastMode::Framed(_) => self.scan_unquoted_field(content, pos),
            FastMode::Escaped(escape) => self.scan_escaped_field(content, pos, escape),
        }
    }

    /// Scan a field that opens with the quote byte at `pos` to its closing
    /// quote.
    ///
    /// The raw byte span for [`Limits::max_field_bytes`] is the content
    /// strictly between the two quotes. It counts escape and doubled quote
    /// bytes and excludes the outer quotes. This matches
    /// `content_start = self.location + 1` in
    /// `borrowed_parser.rs::parse_quoted_field`.
    fn scan_quoted_field(&self, content: &[u8], pos: usize, escape: FrameEscape) -> Option<(usize, FieldEnd, u64)> {
        let content_start = pos + 1;
        let mut cursor = content_start;
        let close = loop {
            match escape {
                FrameEscape::Doubled => {
                    let at = cursor + find1_near(self.quote, &content[cursor..])?;
                    if content.get(at + 1) == Some(&self.quote) {
                        // gamma::skip(stmt.delete_assign, arith.add_to_sub, reason = "without advancing beyond the doubled quote, the scanner repeatedly finds the same escape pair")
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        // #[gamma::skip(literal.int_to_zero, reason = "interrupted campaign: timeout or out of memory")]
                        cursor = at + 2;
                    } else {
                        break at;
                    }
                }
                FrameEscape::Backslash(escape) => {
                    let at = cursor + find2_near(self.quote, escape, &content[cursor..])?;
                    if content[at] == escape {
                        // The escape always consumes the byte after it,
                        // whatever it is: `write_quoted`'s `Backslash` arm
                        // only ever escapes a literal quote or a literal
                        // escape byte, so a real parser reading this back
                        // always treats the pair as one escaped byte. A
                        // dangling escape with nothing after it is not
                        // something this scan resolves on its own.
                        let [_, _, tail @ ..] = &content[at..] else {
                            return None;
                        };
                        // gamma::skip(stmt.delete_assign, arith.sub_to_div, reason = "without advancing beyond the backslash pair, the scanner repeatedly finds the same escape pair")
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        cursor = content.len() - tail.len();
                    } else {
                        break at;
                    }
                }
            }
        };
        let (before_close, _) = content.split_at(close);
        let (_, field) = before_close.split_at(content_start);
        debug_assert_eq!(before_close.len(), close, "the field content ends at the closing quote");
        debug_assert_eq!(
            field.len(),
            close - content_start,
            "the field content starts after the opening quote"
        );
        let newlines = count_newlines(field) + if self.quote == b'\n' { 2 } else { 0 };
        let field_bytes = close - content_start;
        let after = close + 1;
        if after == content.len() {
            Some((field_bytes, FieldEnd::Record, newlines))
        } else if content.get(after) == Some(&self.delimiter) {
            Some((field_bytes, FieldEnd::Delimiter(after), newlines))
        } else {
            // Nothing the emitter writes follows a closing quote other than a
            // delimiter or the record's end.
            None
        }
    }

    /// Scan an unquoted field from `pos` to the next delimiter.
    ///
    /// Because `needs_quotes` passed, this field holds no delimiter, quote,
    /// record ending byte, or bare `\r` in a newline dialect. The first
    /// matching byte is always the true end of the field. If the scan finds a
    /// quote, terminator byte, or bare `\r`, it defers instead of guessing.
    ///
    /// In a newline dialect, the terminator byte is `\n`. The scanned bytes
    /// hold no line feed, so the scanner skips counting them again.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "see `scan_field`'s `inline_always` reason: inlining `scan_field` and `scan_unquoted_field` together saved 1.5%-4.2% across `benches/index.rs`'s `generate` benchmarks"
    )]
    fn scan_unquoted_field(&self, content: &[u8], pos: usize) -> Option<(usize, FieldEnd, u64)> {
        let remaining = &content[pos..];
        let hit = if self.newline {
            find4_near(self.delimiter, self.quote, self.terminator, b'\r', remaining)
        } else {
            find3_near(self.delimiter, self.quote, self.terminator, remaining)
        };
        if self.newline {
            let Some(rel) = hit else {
                return Some((remaining.len(), FieldEnd::Record, 0));
            };
            return (content[pos + rel] == self.delimiter).then_some((rel, FieldEnd::Delimiter(pos + rel), 0));
        }
        let Some(rel) = hit else {
            let newlines = count_newlines(remaining);
            return Some((remaining.len(), FieldEnd::Record, newlines));
        };
        (content[pos + rel] == self.delimiter).then(|| {
            let newlines = count_newlines(remaining.split_at(rel).0);
            (rel, FieldEnd::Delimiter(pos + rel), newlines)
        })
    }

    /// Scan an escaped-unquoted field (`Escape::Mysql` or `Escape::Unquoted`)
    /// to the next unescaped delimiter.
    ///
    /// `write_unquoted_escaped_field` escapes the escape byte, quote byte,
    /// terminator byte, and every other structural byte individually. A bare
    /// copy of any of them means that contract failed, so the scan defers. The scan skips testing for a bare `\r`. The writer escapes `\r`
    /// under both line endings, and the terminator anchors on its lead byte, so
    /// `\r` never ends a field here.
    fn scan_escaped_field(&self, content: &[u8], pos: usize, escape: u8) -> Option<(usize, FieldEnd, u64)> {
        let mut cursor = pos;
        loop {
            let remaining = &content[cursor..];
            let Some(rel) = find4_near(self.delimiter, self.terminator, self.quote, escape, remaining) else {
                return Some((content.len() - pos, FieldEnd::Record, count_newlines(&content[pos..])));
            };
            let at = cursor + rel;
            if content[at] == escape {
                let [_, _, tail @ ..] = &content[at..] else {
                    return None;
                };
                // gamma::skip(stmt.delete_assign, assign_value.default, arith.sub_to_div, reason = "without advancing beyond the escaped pair, the scanner repeatedly finds the same escape byte")
                // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                cursor = content.len() - tail.len();
                continue;
            }
            return (content[at] == self.delimiter).then(|| {
                (at - pos, FieldEnd::Delimiter(at), {
                    let (before_delimiter, _) = content.split_at(at);
                    debug_assert_eq!(before_delimiter.len(), at, "the field ends at the delimiter");
                    let (_, field) = before_delimiter.split_at(pos);
                    count_newlines(field)
                })
            });
        }
    }
}

/// Append the index entry for one record and advance the running line number.
///
/// `validated.total_newlines` includes line feeds in fields, quotes, delimiters,
/// and the terminator. `validated.leading_newlines` shifts the recorded start
/// line past any skipped comments or blank lines.
fn record_entry<X: Write>(
    entries: &mut EntryWriter<'_, X>,
    offset: u64,
    newlines: &mut u64,
    validated: ValidatedRecord,
) -> Result<(), Error> {
    entries.push(offset, *newlines + 1 + validated.leading_newlines)?;
    *newlines += validated.total_newlines;
    Ok(())
}

/// Count line feeds in one encoded record.
#[expect(
    clippy::naive_bytecount,
    reason = "records are short and a byte-count dependency is not worth taking"
)]
fn count_newlines(record: &[u8]) -> u64 {
    #[cfg(test)]
    NEWLINE_SCAN_BYTES.set(NEWLINE_SCAN_BYTES.get() + record.len());
    record.iter().filter(|&&byte| byte == b'\n').count() as u64
}

/// A writer that hashes and measures every byte passing through it.
///
/// The index binds itself to the exact source bytes. Generation must produce
/// the same identity that the reparsing path computes.
struct HashingWriter<W> {
    inner: W,
    hasher: Option<Xxh3>,
    len: u64,
}

impl<W> HashingWriter<W> {
    const fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: None,
            len: 0,
        }
    }

    fn finish_with_tail(mut self, tail: &[u8]) -> io::Result<(u64, [u8; HASH_BYTES])>
    where
        W: Write,
    {
        // #[gamma::skip(cond.always_false, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, relational.eq_to_ne, literal.int_increment, option.is_none_to_is_some, reason = "before this sole finalization no hasher implies zero length, and a zero-length incremental hash contains only empty writes; all replacements choose between identical one-shot and streaming hashes")]
        if self.len == 0 && self.hasher.is_none() {
            let mut remaining = tail;
            while !remaining.is_empty() {
                match self.inner.write(remaining) {
                    Ok(0) => {
                        return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write whole buffer"));
                    }
                    Ok(written) => {
                        if written > remaining.len() {
                            return Err(io::Error::new(io::ErrorKind::InvalidData, WRITE_OVERRAN_BUFFER));
                        }
                        self.len = self
                            .len
                            .checked_add(written as u64)
                            .expect("accepted writes never exceed the tail length, which fits u64");
                        // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "written by cargo gamma suppress 2026-12-11")]
                        remaining = &remaining[written..];
                    }
                    // #[gamma::skip(match_guard.always_true, match_guard.negate, relational.eq_to_ne, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            self.inner.flush()?;
            return Ok((self.len, hash_bytes(tail)));
        }
        self.write_all(tail)?;
        self.flush()?;
        Ok((
            self.len,
            self.hasher
                .as_ref()
                .expect("nonempty writes create a hasher and empty uninitialized writers returned above")
                .digest128()
                .to_le_bytes(),
        ))
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        let accepted = buf
            .get(..written)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, WRITE_OVERRAN_BUFFER))?;
        self.hasher.get_or_insert_with(Xxh3::new).update(accepted);
        self.len = self
            .len
            .checked_add(written as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, OUTPUT_LENGTH_OVERFLOW))?;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZeroUsize;
    use std::io::SeekFrom;

    use super::*;
    use crate::config::{Dialect, InitialSpace, Recovery, Syntax, WriteHeaders};
    use crate::encoding::EncodeVisitor;
    use crate::index::CsvIndex;

    #[test]
    fn a_preserved_blank_record_obeys_the_index_byte_limit() {
        let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
        let limits = Limits::new(1, 1, 1);
        let input = b"\r\n";
        let error = FastValidator::for_format(format)
            .expect("fast validator")
            .validate(input, limits)
            .expect_err("CRLF exceeds one byte");
        let rebuilt = CsvIndex::build(input, IndexOptions { format, limits }).expect_err("CRLF exceeds one byte");
        assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 1 });
        assert_eq!(error.kind(), rebuilt.kind());
    }

    #[derive(Clone, Copy)]
    struct SimpleRow {
        a: &'static str,
        b: u32,
    }

    #[test]
    fn buffered_offsets_check_the_absolute_output_extent() {
        assert_eq!(buffer_offset(3, 5).unwrap(), 8);
        assert_eq!(buffer_offset(u64::MAX, 0).unwrap(), u64::MAX);
        let error = buffer_offset(u64::MAX, 1).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Encode);
        assert_eq!(error.to_string(), OUTPUT_LENGTH_OVERFLOW);
    }

    impl CsvEncode for SimpleRow {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "a", self.a.as_bytes())?;
            visitor.visit_field(1, "b", self.b.to_string().as_bytes())?;
            Ok(())
        }
        fn field_names() -> &'static [&'static str] {
            &["a", "b"]
        }
    }

    #[test]
    fn counted_and_validated_generation_agree_with_headers_and_tight_field_limits() {
        for format in [FormatOptions::CSV, FormatOptions::TSV] {
            for headers in [WriteHeaders::None, WriteHeaders::Auto] {
                for (tight, capacity) in [(false, 1), (false, 8192), (true, 1), (true, 8192)] {
                    for oversized in [false, true] {
                        let limits = if tight { Limits::new(1024, 2, 8) } else { Limits::DEFAULT };
                        let options = IndexOptions {
                            format,
                            limits,
                            ..IndexOptions::default()
                        };
                        let rows = vec![
                            SimpleRow { a: "x", b: 1 },
                            SimpleRow {
                                a: if oversized { "long" } else { "yy" },
                                b: 2,
                            },
                        ];
                        let mut output = Vec::new();
                        let result = generate(
                            &mut output,
                            io::Cursor::new(Vec::new()),
                            rows,
                            options,
                            EmitOptions::new()
                                .headers(headers)
                                .output_chunk_size(NonZeroUsize::new(capacity).expect("nonzero")),
                        );
                        if tight && oversized {
                            let error = result.expect_err("the second row exceeds the field limit");
                            assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
                        } else {
                            let mut reader = result.expect("valid rows fit the limits");
                            reader.verify().expect("matching index positions and checksums");
                            reader
                                .validate_reader(output.as_slice())
                                .expect("the index identifies the generated document");
                            assert_eq!(reader.len(), 2 + u64::from(headers == WriteHeaders::Auto));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn oversized_generated_headers_are_rejected_against_the_record_limit() {
        for format in [FormatOptions::CSV, FormatOptions::TSV] {
            let mut output = Vec::new();
            let error = generate(
                &mut output,
                io::Cursor::new(Vec::new()),
                Vec::<SimpleRow>::new(),
                IndexOptions {
                    format,
                    limits: Limits::new(2, 2, 8),
                    ..IndexOptions::default()
                },
                EmitOptions::new().headers(WriteHeaders::Auto),
            )
            .expect_err("the generated header exceeds the record limit");
            assert_eq!(error.kind(), ErrorKind::RecordTooLarge { limit: 2 });
        }
    }

    #[test]
    fn generation_buffer_flush_boundaries_are_exact() {
        assert!(!should_flush_buffer(7, 8));
        assert!(should_flush_buffer(8, 8));
        assert!(should_flush_buffer(9, 8));
    }

    #[test]
    fn record_validator_finishes_each_independent_record() {
        let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).expect("validator");
        validator.validate(b"a,b\n").expect("first record");
        validator.validate(b"c,d\n").expect("state resets");
        validator
            .validate(b"unterminated,final")
            .expect("finish settles a final record without a terminator");

        let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).expect("validator");
        let error = validator.validate(b"").expect_err("empty input produces no record");
        assert!(
            error.to_string().contains("encoded value does not produce a parser-visible record"),
            "{error}"
        );

        let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).expect("validator");
        let error = validator
            .validate(b"a,b\nc,d\n")
            .expect_err("two records are not one encoded value");
        assert!(
            error
                .to_string()
                .contains("encoded value produces more than one parser-visible record"),
            "{error}"
        );
    }

    #[test]
    fn fast_validator_boundaries_and_scanners_are_exact() {
        let csv = FastValidator::for_format(FormatOptions::CSV).expect("CSV fast validator");
        assert_eq!(csv.validate(b"a,b\n", Limits::new(4, 1, 2)).expect("limits are inclusive"), Some(1));
        assert_eq!(
            csv.validate(b"ab,c\n", Limits::new(5, 2, 2)).expect("field width is inclusive"),
            Some(1)
        );
        assert_eq!(
            csv.validate(b"a,zz\n", Limits::new(5, 1, 2))
                .expect_err("the second field exceeds the exact limit")
                .kind(),
            ErrorKind::FieldTooLarge { limit: 1 }
        );
        let error = csv
            .validate(b"\n", Limits::new(1, 1, 0))
            .expect_err("a preserved blank record still has one field");
        assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 0 });

        assert_eq!(
            csv.scan_quoted_field(b"\"a\"\"b\nc\",z", 0, FrameEscape::Doubled),
            Some((6, FieldEnd::Delimiter(8), 1))
        );
        assert_eq!(
            csv.scan_quoted_field(b"\"\"\"\"", 0, FrameEscape::Doubled),
            Some((2, FieldEnd::Record, 0))
        );
        assert_eq!(
            csv.scan_quoted_field(b"\"\n\"", 0, FrameEscape::Doubled),
            Some((1, FieldEnd::Record, 1))
        );
        assert_eq!(
            csv.scan_quoted_field(b"xx\"ab\"", 2, FrameEscape::Doubled),
            Some((2, FieldEnd::Record, 0))
        );
        assert_eq!(csv.scan_field(b"xx\"ab\"", 2), Some((2, FieldEnd::Record, 0)));
        assert_eq!(csv.scan_quoted_field(b"\"ab\"x", 0, FrameEscape::Doubled), None);

        let backslash_format = FormatOptions::from_dialect(
            Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Backslash(b'\\')).expect("backslash dialect"),
        );
        let backslash = FastValidator::for_format(backslash_format).expect("backslash fast validator");
        assert_eq!(
            backslash.scan_quoted_field(b"\"a\\\"\n\\\\b\",z", 0, FrameEscape::Backslash(b'\\')),
            Some((7, FieldEnd::Delimiter(9), 1))
        );
        assert_eq!(
            backslash.scan_quoted_field(b"\"\\\"\"", 0, FrameEscape::Backslash(b'\\')),
            Some((2, FieldEnd::Record, 0))
        );

        assert_eq!(csv.scan_unquoted_field(b"ab,cd", 0), Some((2, FieldEnd::Delimiter(2), 0)));
        assert_eq!(csv.scan_field(b"xxab,cd", 2), Some((2, FieldEnd::Delimiter(4), 0)));
        assert_eq!(csv.scan_unquoted_field(b"a\"b", 0), None);
        assert_eq!(csv.scan_unquoted_field(b"a\nb", 0), None);
        assert_eq!(csv.scan_unquoted_field(b"ab\rcd", 0), None);

        let byte_ending = FormatOptions::from_dialect(
            Dialect::new(b',', b'"', RecordEnding::Byte(b';'), Escape::DoubleQuote).expect("byte-ending dialect"),
        );
        let byte_ending = FastValidator::for_format(byte_ending).expect("byte-ending fast validator");
        assert_eq!(byte_ending.scan_unquoted_field(b"a\n,b", 0), Some((2, FieldEnd::Delimiter(2), 1)));
        assert_eq!(byte_ending.scan_unquoted_field(b"xxa\nb", 2), Some((3, FieldEnd::Record, 1)));
        assert_eq!(byte_ending.scan_unquoted_field(b"a\rb", 0), Some((3, FieldEnd::Record, 0)));
        assert_eq!(byte_ending.scan_unquoted_field(b"a\"b", 0), None);
        assert_eq!(byte_ending.scan_unquoted_field(b"a;b", 0), None);

        let escaped_format = FormatOptions::from_dialect(
            Dialect::new(b',', b'"', RecordEnding::Byte(b';'), Escape::Unquoted(b'\\')).expect("escaped dialect"),
        )
        .quoting(Quoting::Never);
        let escaped = FastValidator::for_format(escaped_format).expect("escaped fast validator");
        assert_eq!(
            escaped.scan_escaped_field(b"a\\\n\\,b,c", 0, b'\\'),
            Some((6, FieldEnd::Delimiter(6), 1))
        );
        assert_eq!(escaped.scan_escaped_field(b"xxa\nb", 2, b'\\'), Some((3, FieldEnd::Record, 1)));
        assert_eq!(escaped.scan_escaped_field(b"xx\nb", 2, b'\\'), Some((2, FieldEnd::Record, 1)));
        assert_eq!(
            escaped.scan_escaped_field(b"xx\n\\\n,", 2, b'\\'),
            Some((3, FieldEnd::Delimiter(5), 2))
        );
        assert_eq!(escaped.scan_field(b"xxa\\\n\\,b,c", 2), Some((6, FieldEnd::Delimiter(8), 1)));
        assert_eq!(escaped.scan_escaped_field(b"a\\", 0, b'\\'), None);
        assert_eq!(escaped.scan_escaped_field(b"a\"b", 0, b'\\'), None);
        assert_eq!(escaped.scan_escaped_field(b"a;b", 0, b'\\'), None);
    }

    #[test]
    fn record_entry_and_hashing_writer_report_exact_bytes_and_errors() {
        struct Liar;
        impl Write for Liar {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len() + 1)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let index = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut entries| {
            let mut newlines = 2;
            record_entry(&mut entries, 5, &mut newlines, ValidatedRecord::plain(3)).expect("entry");
            record_entry(&mut entries, 9, &mut newlines, ValidatedRecord::plain(0)).expect("entry");
            assert_eq!(newlines, 5);
            assert_eq!(entries.count(), 2);
            let header = encode_header(10, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 2);
            entries.finish(&header).expect("finish")
        });
        let mut reader = CsvIndexReader::new(index).expect("a finished index reads back");
        assert_eq!(reader.record_offset(0).expect("first"), Some(5));
        assert_eq!(reader.record_line(0).expect("first"), Some(3));
        assert_eq!(reader.record_offset(1).expect("second"), Some(9));
        assert_eq!(reader.record_line(1).expect("second"), Some(6));

        let error = HashingWriter::new(Liar)
            .write(b"abc")
            .expect_err("writer over-reporting is invalid");
        assert_eq!(error.to_string(), "Write implementation reported more bytes than the buffer holds");

        let mut writer = HashingWriter::new(Vec::new());
        writer.len = u64::MAX;
        let error = writer.write(b"x").expect_err("output length cannot exceed u64");
        assert_eq!(error.to_string(), "output length exceeds u64");
    }

    #[test]
    fn test_fast_validator_for_format() {
        let raw = FormatOptions::CSV.quoting(Quoting::Raw);
        assert!(FastValidator::for_format(raw).is_none());

        let skip_space = FormatOptions::CSV.initial_space(InitialSpace::Skip);
        assert!(FastValidator::for_format(skip_space).is_none());

        let no_quote_syntax = FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::NONE));
        assert!(FastValidator::for_format(no_quote_syntax).is_none());

        let backslash = FormatOptions::from_dialect(Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Backslash(b'\\')).unwrap());
        let val = FastValidator::for_format(backslash).expect("backslash validator");
        assert_eq!(val.validate(b"\"a\\\"b\",c\n", Limits::DEFAULT).unwrap(), Some(1));

        let mysql = FormatOptions::MYSQL;
        let val_mysql = FastValidator::for_format(mysql).expect("mysql validator");
        assert_eq!(val_mysql.validate(b"a\\,b,c\n", Limits::DEFAULT).unwrap(), Some(1));
    }

    #[test]
    fn test_fast_validator_validate_branches() {
        let fmt = FormatOptions::CSV;
        let val = FastValidator::for_format(fmt).unwrap();

        // Mismatched terminator
        assert_eq!(val.validate(b"foo,bar", Limits::DEFAULT).unwrap(), None);

        // CRLF terminator
        let val_crlf = FastValidator::for_format(FormatOptions::RFC4180).unwrap();
        assert!(val_crlf.validate(b"a,b\r\n", Limits::DEFAULT).unwrap().is_some());
        assert_eq!(val_crlf.validate(b"a,b\n", Limits::DEFAULT).unwrap(), None);

        // Blank line preserve vs skip
        let blank_skip = FastValidator::for_format(FormatOptions::CSV.blank_records(BlankRecords::Skip)).unwrap();
        assert_eq!(blank_skip.validate(b"\n", Limits::DEFAULT).unwrap_err().kind(), ErrorKind::Encode);

        let blank_zero_fields = val.validate(b"\n", Limits::new(100, 100, 0));
        assert_eq!(blank_zero_fields.unwrap_err().kind(), ErrorKind::TooManyFields { limit: 0 });

        let blank_valid = val.validate(b"\n", Limits::DEFAULT).unwrap();
        assert_eq!(blank_valid, Some(1));

        // Record too large
        assert_eq!(
            val.validate(b"hello,world\n", Limits::new(4, 100, 10)).unwrap_err().kind(),
            ErrorKind::RecordTooLarge { limit: 4 }
        );

        // Field count limit
        assert_eq!(
            val.validate(b"a,b,c\n", Limits::new(100, 100, 2)).unwrap_err().kind(),
            ErrorKind::TooManyFields { limit: 2 }
        );

        // Field byte limit
        assert_eq!(
            val.validate(b"toolong,b\n", Limits::new(100, 3, 10)).unwrap_err().kind(),
            ErrorKind::FieldTooLarge { limit: 3 }
        );

        // Quoted field with doubled quote and newlines
        let res = val.validate(b"\"line1\nline2\"\"continued\",val\n", Limits::DEFAULT).unwrap();
        assert_eq!(res, Some(2));

        // Quoted field with closing quote followed by non-delimiter
        assert_eq!(val.validate(b"\"hello\"world,val\n", Limits::DEFAULT).unwrap(), None);

        // Backslash quoted escape mode
        let backslash = FormatOptions::from_dialect(Dialect::new(b',', b'"', RecordEnding::Newline, Escape::Backslash(b'\\')).unwrap());
        let val_b = FastValidator::for_format(backslash).unwrap();
        assert!(val_b.validate(b"\"a\\\"b\",c\n", Limits::DEFAULT).unwrap().is_some());
        assert!(val_b.validate(b"\"a\\\nb\"\n", Limits::DEFAULT).unwrap().is_some());
        assert_eq!(val_b.validate(b"\"a\\", Limits::DEFAULT).unwrap(), None);
        assert_eq!(val_b.validate(b"\"a\\\n", Limits::DEFAULT).unwrap(), None);

        // Non-newline ending
        let custom_ending = FormatOptions::from_dialect(Dialect::new(b',', b'"', RecordEnding::Byte(b';'), Escape::DoubleQuote).unwrap());
        let custom_val = FastValidator::for_format(custom_ending).unwrap();
        custom_val.validate(b"a,b;", Limits::DEFAULT).unwrap();

        // Escaped format validations
        let val_mysql = FastValidator::for_format(FormatOptions::MYSQL).unwrap();
        // MySQL uses \n as record ending
        let valid_mysql = val_mysql.validate(b"hello\\,world,second\n", Limits::DEFAULT).unwrap();
        assert!(valid_mysql.is_some());

        // Dangling escape in escaped mode
        assert_eq!(val_mysql.validate(b"hello\\", Limits::DEFAULT).unwrap(), None);
        assert_eq!(val_mysql.validate(b"hello\\\n", Limits::DEFAULT).unwrap(), None);
        // Bare quote in escaped mode returns None
        assert_eq!(val_mysql.validate(b"hello\"world\n", Limits::DEFAULT).unwrap(), None);
    }

    #[test]
    fn test_record_validator() {
        let invalid_fmt = FormatOptions::CSV.delimiter(b'"');
        assert_eq!(
            RecordValidator::new(invalid_fmt, Limits::DEFAULT).err().unwrap().kind(),
            ErrorKind::Configuration
        );

        let mut rv = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
        rv.validate(b"a,b\n").unwrap();
        // Empty produce no record error
        assert_eq!(rv.validate(b"").unwrap_err().kind(), ErrorKind::Encode);
        // Multiple records error
        assert_eq!(rv.validate(b"a,b\nc,d\n").unwrap_err().kind(), ErrorKind::Encode);

        // validate_record fallback
        let raw = FormatOptions::CSV.quoting(Quoting::Raw);
        let mut rv_raw = None;
        assert_eq!(
            super::validate_record(None, &mut rv_raw, b"a,b\n", raw, Limits::DEFAULT).unwrap(),
            ValidatedRecord::plain(1)
        );
        assert!(rv_raw.is_some());

        // COR6: fallback validation records parser-visible start offset and line past leading comments/blanks
        {
            struct RawRow(&'static str);
            impl CsvEncode for RawRow {
                fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
                    visitor.visit_field(0, "a", self.0.as_bytes())
                }
                fn field_names() -> &'static [&'static str] {
                    &["a"]
                }
            }
            let commented = FormatOptions::COMMENTED_CSV.quoting(Quoting::Raw).blank_records(BlankRecords::Skip);
            let mut csv_out = Vec::new();
            let mut idx_out = io::Cursor::new(Vec::new());
            let rows = [RawRow("# comment\n\nfirst"), RawRow("# second comment\nsecond")];
            let mut gen_reader = generate(
                &mut csv_out,
                &mut idx_out,
                rows,
                IndexOptions::new().format(commented),
                EmitOptions::new().headers(WriteHeaders::None),
            )
            .expect("generate with leading comments and blank lines");
            let built = super::super::CsvIndex::build(&csv_out, IndexOptions::new().format(commented)).expect("build index");
            assert_eq!(gen_reader.len(), built.len() as u64);
            for i in 0..built.len() {
                assert_eq!(gen_reader.record_offset(i).unwrap(), built.record_offset(i));
                assert_eq!(gen_reader.record_line(i).unwrap(), built.record_line(i));
            }

            // COR52: source CSV I/O error is labeled distinctly from index I/O error
            let source_err = generate(
                FailingReaderWriter,
                io::Cursor::new(Vec::new()),
                [RawRow("a")],
                IndexOptions::default(),
                EmitOptions::new().headers(WriteHeaders::None),
            )
            .err()
            .unwrap();
            assert_eq!(source_err.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
            let source_io = std::error::Error::source(&source_err).unwrap();
            assert!(source_io.to_string().contains("source CSV"), "{source_io}");
            assert!(source_io.source().is_some());

            // WriteBom::Emit + ReadBom::Preserve exercises BOM-prefixed first-record validation.
            let bom_preserve = FormatOptions::CSV.write_bom(WriteBom::Emit).read_bom(ReadBom::Preserve);
            let mut csv_bom = Vec::new();
            let mut idx_bom = io::Cursor::new(Vec::new());
            let bom_reader = generate(
                &mut csv_bom,
                &mut idx_bom,
                [RawRow("hello")],
                IndexOptions::new().format(bom_preserve),
                EmitOptions::new().headers(WriteHeaders::None),
            )
            .expect("generate with WriteBom::Emit + ReadBom::Preserve");
            assert_eq!(bom_reader.len(), 1);
            assert!(csv_bom.starts_with(BOM));

            // WriteBom::Emit + ReadBom::Reject rejects BOM-prefixed first record.
            let bom_reject = FormatOptions::CSV.write_bom(WriteBom::Emit).read_bom(ReadBom::Reject);
            let mut csv_rej = Vec::new();
            let mut idx_rej = io::Cursor::new(Vec::new());
            let bom_err = generate(
                &mut csv_rej,
                &mut idx_rej,
                [RawRow("hello")],
                IndexOptions::new().format(bom_reject),
                EmitOptions::new().headers(WriteHeaders::None),
            )
            .expect_err("ReadBom::Reject must reject emitted BOM");
            assert_eq!(bom_err.kind(), ErrorKind::RejectedBom);

            // add_visible_offset overflow check
            let overflow = add_visible_offset(u64::MAX, 1).unwrap_err();
            assert_eq!(overflow.kind(), ErrorKind::Encode);

            // finish_with_tail rejects an over-reporting Write implementation
            let sink = HashingWriter::new(OverReportingWriter);
            let overrun = sink.finish_with_tail(b"abc").unwrap_err();
            assert_eq!(overrun.kind(), io::ErrorKind::InvalidData);
        }

        // FastValidator validate with record shorter than terminator
        let val = FastValidator::for_format(FormatOptions::CSV).unwrap();
        assert_eq!(val.validate(b"", Limits::DEFAULT).unwrap(), None);
    }

    struct OverReportingWriter;
    impl Write for OverReportingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len() + 1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct FailingReaderWriter;
    impl Read for FailingReaderWriter {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for FailingReaderWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }
    impl Seek for FailingReaderWriter {
        fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }

    struct ErrorRow;
    impl CsvEncode for ErrorRow {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, _visitor: &mut V) -> Result<(), Error> {
            Err(Error::detailed(ErrorKind::Encode, "custom error"))
        }
        fn field_names() -> &'static [&'static str] {
            &["a"]
        }
    }

    struct CountingWriter {
        writes_until_fail: usize,
    }
    impl Write for CountingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.writes_until_fail == 0 {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            } else {
                self.writes_until_fail -= 1;
                Ok(buf.len())
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.writes_until_fail == 0 {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            } else {
                Ok(())
            }
        }
    }
    impl Read for CountingWriter {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    impl Seek for CountingWriter {
        fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }

    struct FlushFailWriter;
    impl Write for FlushFailWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }

    #[derive(Debug)]
    struct SeekFailIndex {
        seeks: usize,
    }
    impl Read for SeekFailIndex {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for SeekFailIndex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Seek for SeekFailIndex {
        fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
            if self.seeks == 0 {
                Err(io::Error::from(io::ErrorKind::BrokenPipe))
            } else {
                self.seeks -= 1;
                Ok(0)
            }
        }
    }

    #[test]
    fn generate_rejects_invalid_format_configuration() {
        let rows = [SimpleRow { a: "boston", b: 10 }];
        let invalid_opts = IndexOptions {
            format: FormatOptions::CSV.delimiter(b'"'),
            limits: Limits::DEFAULT,
        };
        assert_eq!(
            crate::index::generate(Vec::new(), io::Cursor::new(Vec::new()), rows, invalid_opts, EmitOptions::default())
                .unwrap_err()
                .kind(),
            ErrorKind::Configuration
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn generate_path_reports_missing_parent_directory() {
        let rows = [SimpleRow { a: "boston", b: 10 }];
        let directory = tempfile::tempdir().expect("temporary directory");
        let non_existent_source = directory.path().join("missing/source.csv");
        let non_existent_idx = directory.path().join("missing/index.idx");
        assert_eq!(
            crate::index::generate_path(
                &non_existent_source,
                &non_existent_idx,
                rows,
                IndexOptions::default(),
                EmitOptions::default(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn generate_propagates_output_index_and_bom_write_failures() {
        let rows = [SimpleRow { a: "b", b: 1 }];
        assert_eq!(
            crate::index::generate(
                FailingReaderWriter,
                io::Cursor::new(Vec::new()),
                rows,
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );

        assert_eq!(
            crate::index::generate(
                Vec::new(),
                FailingReaderWriter,
                rows,
                IndexOptions::default(),
                EmitOptions::new()
                    .output_chunk_size(NonZeroUsize::new(16).expect("nonzero"))
                    .headers(WriteHeaders::Auto),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );

        assert_eq!(
            crate::index::generate(
                FailingReaderWriter,
                io::Cursor::new(Vec::new()),
                rows,
                IndexOptions {
                    format: FormatOptions::CSV.write_bom(WriteBom::Emit),
                    limits: Limits::DEFAULT,
                },
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );
    }

    #[test]
    fn generate_propagates_typed_row_encoding_errors() {
        assert_eq!(
            crate::index::generate(
                Vec::new(),
                io::Cursor::new(Vec::new()),
                [ErrorRow],
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Encode
        );
    }

    #[test]
    fn generate_flushes_at_chunk_threshold_and_propagates_sink_flush_failures() {
        let many_rows: Vec<_> = (0..50)
            .map(|i| SimpleRow {
                a: "testing_threshold_flushing",
                b: i,
            })
            .collect();
        crate::index::generate(
            Vec::new(),
            io::Cursor::new(Vec::new()),
            many_rows,
            IndexOptions::default(),
            EmitOptions::new().output_chunk_size(NonZeroUsize::new(32).expect("nonzero")),
        )
        .unwrap();

        let rows = [SimpleRow { a: "test_flush", b: 1 }, SimpleRow { a: "test_flush_2", b: 2 }];
        assert_eq!(
            crate::index::generate(
                CountingWriter { writes_until_fail: 0 },
                io::Cursor::new(Vec::new()),
                rows,
                IndexOptions::default(),
                EmitOptions::new().output_chunk_size(NonZeroUsize::new(8).expect("nonzero")),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );

        assert_eq!(
            crate::index::generate(
                FlushFailWriter,
                io::Cursor::new(Vec::new()),
                rows,
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );
    }

    #[test]
    fn generate_propagates_index_seek_failures_during_setup_and_finalization() {
        let rows = [SimpleRow { a: "test_flush", b: 1 }, SimpleRow { a: "test_flush_2", b: 2 }];
        let flushed_rows = || (0..4000).map(|i| SimpleRow { a: "boston", b: i });
        assert_eq!(
            crate::index::generate(
                Vec::new(),
                SeekFailIndex { seeks: 0 },
                rows,
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );
        assert_eq!(
            crate::index::generate(
                Vec::new(),
                SeekFailIndex { seeks: 1 },
                flushed_rows(),
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );
        assert_eq!(
            crate::index::generate(
                Vec::new(),
                SeekFailIndex { seeks: 2 },
                flushed_rows(),
                IndexOptions::default(),
                EmitOptions::new(),
            )
            .unwrap_err()
            .kind(),
            ErrorKind::Io(io::ErrorKind::BrokenPipe)
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn test_hashing_writer_overflow() {
        let mut writer = HashingWriter::new(Vec::new());
        writer.len = u64::MAX - 2;
        let buf = [0u8; 8];
        assert_eq!(writer.write(&buf).unwrap_err().kind(), io::ErrorKind::InvalidData);
        writer.flush().unwrap();

        // crate::index::generate_path and crate::index::generate with headers
        let directory = tempfile::tempdir().unwrap();
        let src_p = directory.path().join("generated.csv");
        let idx_p = directory.path().join("generated.idx");
        let rows = [SimpleRow { a: "boston", b: 1 }, SimpleRow { a: "austin", b: 2 }];
        crate::index::generate_path(
            &src_p,
            &idx_p,
            rows,
            IndexOptions::default(),
            EmitOptions::new()
                .headers(WriteHeaders::Auto)
                .output_chunk_size(NonZeroUsize::new(16).expect("nonzero")),
        )
        .unwrap();
        let loaded = CsvIndex::load(&idx_p).unwrap();
        assert_eq!(loaded.len(), 3);

        // crate::index::generate with BOM and headers
        let mut out_writer = Vec::new();
        let mut idx_writer = io::Cursor::new(Vec::new());
        let reader = crate::index::generate(
            &mut out_writer,
            &mut idx_writer,
            rows,
            IndexOptions {
                format: FormatOptions::CSV.write_bom(WriteBom::Emit),
                ..IndexOptions::default()
            },
            EmitOptions::new().headers(WriteHeaders::Auto),
        )
        .unwrap();
        assert_eq!(reader.len(), 3);

        // crate::index::generate with TSV format (RecordValidator)
        let tsv_rows = [SimpleRow { a: "boston", b: 1 }, SimpleRow { a: "austin", b: 2 }];
        let tsv_res = crate::index::generate(
            Vec::new(),
            io::Cursor::new(Vec::new()),
            tsv_rows,
            IndexOptions {
                format: FormatOptions::TSV,
                ..IndexOptions::default()
            },
            EmitOptions::new(),
        );
        tsv_res.unwrap();

        // crate::index::generate with Backslash escape and quoted strings
        let esc_rows = [
            SimpleRow {
                a: "hello \"world\"",
                b: 1,
            },
            SimpleRow { a: "plain", b: 2 },
        ];
        let esc_res = crate::index::generate(
            Vec::new(),
            io::Cursor::new(Vec::new()),
            esc_rows,
            IndexOptions {
                format: FormatOptions::CSV.escape(Escape::Backslash(b'\\')),
                ..IndexOptions::default()
            },
            EmitOptions::new(),
        );
        esc_res.unwrap();
    }
}
