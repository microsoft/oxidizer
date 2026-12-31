// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::{self, Read, Seek, SeekFrom, Write};

use coseva_unsafe::xxh3;
use xxhash_rust::xxh3::{Xxh3 as FallbackXxh3, xxh3_128};

use super::block::{BLOCK_HEADER_BYTES, BLOCK_RECORDS, DIRECTORY_ENTRY_BYTES, MAX_ENTRY_BYTES};
use crate::config::{
    BlankRecords, Dialect, Escape, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom, RecordEnding,
    Recovery, Syntax, Tail, Whitespace, WriteBom,
};
use crate::index::IndexOptions;
use crate::stream::adapters::IoReader;
use crate::{Error, ErrorKind, Location};
#[cfg(test)]
mod survivor_tests;

const MAGIC: &[u8; 8] = b"BCSVIDX2";
/// Current persisted index format version; any other version is rejected.
///
/// An index is a fixed header, the record positions, then a trailer of two
/// checksums. The positions are stored in blocks of [`BLOCK_RECORDS`]: each
/// block holds its first record whole, then every later record as deltas at
/// the narrowest width the block needs. A directory of each block's position
/// follows the blocks, so one record is found in constant time.
///
/// The trailer holds the entries checksum, then the header checksum. The
/// header checksum is a one-shot hash of the header, and the entries checksum
/// hashes the header checksum followed by a digest of the entries (see
/// [`trailer_checksums`]), so the header of one index spliced onto the
/// entries of another fails it. The digest is accumulated while entries are
/// written or streamed back in, so neither checksum needs the payload reread.
///
/// Every checksum, like the source identity, is an unkeyed XXH3 digest. It
/// detects accidental damage, not deliberate edits: anyone can write an index
/// whose checksums pass, so an index file is trusted input unless something
/// outside it protects its integrity.
const VERSION: u32 = 11;
pub(super) const HASH_BYTES: usize = 16;
/// Byte length of the encoded format options in the fixed header.
///
/// Stores 17 bytes of single-byte dialect and option fields, followed by two
/// fixed-width separator-tail slots (delimiter tail, then record-ending tail).
/// Each tail slot holds a 1-byte length `len <= Tail::MAX` followed by
/// `Tail::MAX` bytes where trailing bytes at indices `len..Tail::MAX` must be
/// zero-padded.
const FORMAT_BYTES: usize = 17 + 2 * (1 + Tail::MAX);
pub(super) const FIXED_HEADER_BYTES: usize = 8 + 4 + 8 + HASH_BYTES + FORMAT_BYTES + 24 + 8;
/// Width of one stored checksum.
pub(super) const CHECKSUM_BYTES: usize = HASH_BYTES;
/// Byte length of the index trailer.
///
/// Holds the entries checksum followed by the header checksum.
pub(super) const TRAILER_BYTES: usize = 2 * CHECKSUM_BYTES;
pub(super) const INDEX_LENGTH_OVERFLOW: &str = "index length overflows u64";
pub(super) const RECORD_OFFSET_EXCEEDS_SOURCE: &str = "record offset exceeds source";
pub(super) const RECORD_OFFSET_NOT_USIZE: &str = "record offset does not fit this platform's address width";
pub(super) const RECORD_OFFSETS_NOT_INCREASING: &str = "record offsets are not strictly increasing";
pub(super) const RECORD_LINES_INVALID: &str = "record lines are not valid and nondecreasing";
pub(super) const INDEX_TRUNCATED: &str = "index is truncated";
const INDEX_MAGIC_MISMATCH: &str = "index magic does not match";
pub(super) const UNSUPPORTED_INDEX_VERSION: &str = "unsupported index version";
pub(super) const READ_OVERRAN_BUFFER: &str = "Read implementation returned more bytes than the buffer holds";
const SOURCE_LENGTH_OVERFLOW: &str = "source length exceeds u64";
pub(super) const RECORD_LIMIT_NOT_USIZE: &str = "record limit does not fit usize";
pub(super) const FIELD_LIMIT_NOT_USIZE: &str = "field limit does not fit usize";
pub(super) const FIELD_COUNT_LIMIT_NOT_USIZE: &str = "field-count limit does not fit usize";
const INDEX_CURSOR_OVERFLOW: &str = "index cursor overflow";
pub(super) const LOCATION_TABLE_LENGTH_MISMATCH: &str = "location table length does not match";
const INDEX_ENTRIES_CHECKSUM_MISMATCH: &str = "index entries checksum does not match";
const INDEX_HEADER_CHECKSUM_MISMATCH: &str = "index header checksum does not match";
pub(super) const RECORD_COUNT_NOT_USIZE: &str = "record count does not fit usize";
pub(super) const TOO_MANY_RECORDS: &str = "too many records";
pub(super) const ENCODED_VALUE_NO_RECORD: &str = "encoded value does not produce a parser-visible record";
pub(super) const ENCODED_VALUE_MULTIPLE_RECORDS: &str = "encoded value produces more than one parser-visible record";
pub(super) const WRITE_OVERRAN_BUFFER: &str = "Write implementation reported more bytes than the buffer holds";
pub(super) const OUTPUT_LENGTH_OVERFLOW: &str = "output length exceeds u64";
const INDEX_DESTINATION_NOT_EMPTY: &str = "index destination must be empty";
pub(super) const INDEX_BLOCK_WIDTHS_INVALID: &str = "index block widths are invalid";
pub(super) const INDEX_DIRECTORY_MISMATCH: &str = "index block directory does not match its blocks";
const INDEX_FORMAT_MISMATCH: &str = "index format does not match the expected format";
pub(super) const INDEX_CHANGED: &str = "index changed after it was opened";

pub(super) fn record_out_of_range(record: usize) -> Error {
    Error::new(ErrorKind::RecordOutOfRange { record }, Location::UNKNOWN)
}

/// Widen a `usize` to the `u64` the index format stores it in.
///
/// `usize` is never wider than `u64` on any target this crate builds for, so
/// the cast never truncates.
pub(super) const fn widen(value: usize) -> u64 {
    value as u64
}

/// Narrow a `u64` read out of an index file.
///
/// The value is untrusted, so on a 32-bit host this genuinely rejects a file
/// written on a 64-bit one. The target type also permits testing narrower
/// platform bounds on a 64-bit host.
pub(super) fn narrow<T: TryFrom<u64>>(value: u64, what: &'static str) -> Result<T, Error> {
    T::try_from(value).map_err(|_error| Error::detailed(ErrorKind::InvalidIndex, what))
}

/// Decoded fixed header shared by eager and lazy index readers.
#[derive(Clone, Copy)]
pub(super) struct IndexHeader {
    pub(super) source_len: u64,
    pub(super) source_hash: [u8; HASH_BYTES],
    pub(super) format: FormatOptions,
    pub(super) limits: Limits,
    pub(super) count: u64,
}

/// How much of a stored header a reader takes on trust.
#[derive(Clone, Copy, Debug)]
pub(super) struct Trust {
    /// The only format accepted, or `None` to accept whichever is stored.
    format: Option<FormatOptions>,
    /// The largest limits a parser built from the index applies.
    ceiling: Limits,
}

impl Trust {
    /// Any stored format, with limits no larger than [`Limits::DEFAULT`].
    pub(super) const DEFAULT: Self = Self {
        format: None,
        ceiling: Limits::DEFAULT,
    };

    /// Only `options.format`, with limits no larger than `options.limits`.
    pub(super) const fn exact(options: IndexOptions) -> Self {
        Self {
            format: Some(options.format),
            ceiling: options.limits,
        }
    }

    /// Compute the effective parsing limits for `header`.
    ///
    /// Caps each stored limit field against the configured ceiling.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::InvalidIndex`] when a format is expected and the
    /// stored one differs.
    pub(super) fn limits(self, header: &IndexHeader) -> Result<Limits, Error> {
        if self.format.is_some_and(|format| format != header.format) {
            return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_FORMAT_MISMATCH));
        }
        let stored = header.limits;
        Ok(Limits::new(
            stored.max_record_bytes.min(self.ceiling.max_record_bytes),
            stored.max_field_bytes.min(self.ceiling.max_field_bytes),
            stored.max_fields.min(self.ceiling.max_fields),
        ))
    }
}

pub(super) fn io_parser_at<R: Read + Seek>(
    source: R,
    source_len: u64,
    format: FormatOptions,
    limits: Limits,
    location: Location,
) -> Result<IoReader<R>, Error> {
    let mut reader = index_io_parser(source, source_len, format, limits)?;
    reader.seek(location)?;
    Ok(reader)
}

pub(super) fn index_io_parser<R: Read + Seek>(
    mut source: R,
    source_len: u64,
    format: FormatOptions,
    limits: Limits,
) -> Result<IoReader<R>, Error> {
    let len = source.seek(SeekFrom::End(0)).map_err(Error::io_at_start)?;
    if len != source_len {
        return Err(Error::new(ErrorKind::SourceMismatch, Location::UNKNOWN));
    }
    // #[gamma::skip(fallback.unwrap_or_to_default, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, reason = "these replacements keep capacity positive; IoReader handles refills and buffer growth independently of this initial allocation hint")]
    let buffer_capacity = usize::try_from(source_len).unwrap_or(4096).clamp(256, 4096);
    IoReader::with_options(
        source,
        format.read_bom(ReadBom::Preserve),
        ParseOptions::new()
            .limits(limits)
            .headers(Headers::None)
            .buffer_capacity(buffer_capacity),
    )
}

/// Turn one stored position into an absolute parser location.
pub(super) fn entry_location(offset: u64, line: u64, source_len: u64, record: usize) -> Result<Location, Error> {
    entry_location_as::<usize>(offset, line, source_len, record)
}

pub(super) fn entry_location_as<Offset: TryFrom<u64>>(offset: u64, line: u64, source_len: u64, record: usize) -> Result<Location, Error>
where
    usize: From<Offset>,
{
    if offset >= source_len {
        return Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_OFFSET_EXCEEDS_SOURCE));
    }
    let byte = usize::from(narrow::<Offset>(offset, RECORD_OFFSET_NOT_USIZE)?);
    Ok(Location {
        byte,
        line,
        record: record as u64,
        field: 0,
    })
}

/// Reject stored positions that cannot describe a record of the source.
pub(super) fn check_entry(
    offset: u64,
    line: u64,
    source_len: u64,
    previous_offset: Option<u64>,
    previous_line: Option<u64>,
) -> Result<(), Error> {
    check_entry_bounds(offset, line, source_len)?;
    if previous_offset.is_some_and(|previous| offset <= previous) {
        return Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_OFFSETS_NOT_INCREASING));
    }
    if previous_line.is_some_and(|previous| line < previous) {
        return Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_LINES_INVALID));
    }
    Ok(())
}

/// Reject a single lazily read entry without inventing a predecessor.
pub(super) fn check_first_entry(offset: u64, line: u64, source_len: u64) -> Result<(), Error> {
    check_entry_bounds(offset, line, source_len)
}

fn check_entry_bounds(offset: u64, line: u64, source_len: u64) -> Result<(), Error> {
    if offset >= source_len {
        return Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_OFFSET_EXCEEDS_SOURCE));
    }
    if line == 0 {
        return Err(Error::detailed(ErrorKind::InvalidIndex, RECORD_LINES_INVALID));
    }
    Ok(())
}

/// Where the entries of a stored index lie, after the header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Layout {
    /// Bytes between the header and the trailer.
    pub(super) entries_len: u64,
    /// Bytes of blocks before the block directory.
    pub(super) blocks_len: u64,
}

impl Layout {
    /// Compute the layout of a `file_len`-byte index with `count` records.
    ///
    /// Rejects lengths that cannot represent `count` records. Because block
    /// sizes depend on chosen delta widths, the block section length is
    /// bounded between the narrowest and widest valid encodings.
    pub(super) fn of(count: u64, file_len: u64) -> Result<Self, Error> {
        let overflow = || Error::detailed(ErrorKind::InvalidIndex, INDEX_LENGTH_OVERFLOW);
        let mismatch = || Error::detailed(ErrorKind::InvalidIndex, LOCATION_TABLE_LENGTH_MISMATCH);
        let fixed = (FIXED_HEADER_BYTES + TRAILER_BYTES) as u64;
        let blocks = count.div_ceil(BLOCK_RECORDS as u64);
        let entries = count - blocks;
        let directory = blocks * DIRECTORY_ENTRY_BYTES as u64;
        let headers = blocks * BLOCK_HEADER_BYTES as u64;
        let narrowest = headers.checked_add(entries).ok_or_else(overflow)?;
        let widest = entries
            .checked_mul(MAX_ENTRY_BYTES as u64)
            .and_then(|bytes| bytes.checked_add(headers))
            .ok_or_else(overflow)?;
        let entries_len = file_len.checked_sub(fixed).ok_or_else(mismatch)?;
        let blocks_len = entries_len.checked_sub(directory).ok_or_else(mismatch)?;
        if !(narrowest..=widest).contains(&blocks_len) {
            return Err(mismatch());
        }
        Ok(Self { entries_len, blocks_len })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SourceMismatchCause {
    Length { expected: u64, actual: u64 },
    Digest,
}

impl core::fmt::Display for SourceMismatchCause {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::Length { expected, actual } => {
                write!(f, "source length mismatch: expected {expected} bytes, got {actual}")
            }
            Self::Digest => f.write_str("source content digest mismatch"),
        }
    }
}

impl std::error::Error for SourceMismatchCause {}

#[cold]
#[inline(never)]
pub(super) fn source_length_mismatch(expected: u64, actual: u64) -> Error {
    Error::from_source(ErrorKind::SourceMismatch, SourceMismatchCause::Length { expected, actual })
}

#[cold]
#[inline(never)]
pub(super) fn source_digest_mismatch() -> Error {
    Error::from_source(ErrorKind::SourceMismatch, SourceMismatchCause::Digest)
}

/// Confirm that a streamed source matches a recorded length and hash.
pub(super) fn validate_identity(source: impl Read, source_len: u64, source_hash: [u8; HASH_BYTES]) -> Result<(), Error> {
    let mut reader = HashingReader::new(source);
    io::copy(&mut reader, &mut io::sink()).map_err(Error::io_at_start)?;
    if reader.len != source_len {
        return Err(source_length_mismatch(source_len, reader.len));
    }
    if reader.hasher.digest128().to_le_bytes() != source_hash {
        return Err(source_digest_mismatch());
    }
    Ok(())
}

/// Seek within an index, reporting failures as index I/O errors.
pub(super) fn index_seek(index: &mut impl Seek, position: SeekFrom) -> Result<u64, Error> {
    Ok(index.seek(position)?)
}

/// Reject an index destination that is not empty.
///
/// Leaves an empty destination positioned at byte 0. A `Write + Seek`
/// destination cannot be truncated, so stale bytes past the new index would
/// survive the write and make the index unreadable. Failing here avoids
/// reading any of the source first.
pub(super) fn require_empty_index(index: &mut impl Seek) -> Result<(), Error> {
    if index_seek(index, SeekFrom::End(0))? != 0 {
        return Err(Error::detailed(ErrorKind::Configuration, INDEX_DESTINATION_NOT_EMPTY));
    }
    Ok(())
}

/// Write the final header and trailer checksums of a streamed index, then flush.
///
/// Overwrites the placeholder header at byte 0 and appends the trailer
/// checksums immediately after `entries_len` entry bytes using the
/// streaming `entries_digest`, avoiding a reread of the payload.
pub(super) fn finish_index(
    index: &mut (impl Write + Seek),
    header: &[u8],
    entries_len: u64,
    entries_digest: [u8; CHECKSUM_BYTES],
) -> Result<(), Error> {
    index_seek(index, SeekFrom::Start(0))?;
    index.write_all(header)?;
    let end = entries_len
        .checked_add(FIXED_HEADER_BYTES as u64)
        .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_LENGTH_OVERFLOW))?;
    // Append-mode files accept the seek to zero but append the header instead.
    if index_seek(index, SeekFrom::End(0))? != end {
        return Err(Error::detailed(
            ErrorKind::Configuration,
            "index destination must support overwriting the header after a seek",
        ));
    }
    for checksum in trailer_checksums(header, entries_digest) {
        index.write_all(&checksum)?;
    }
    Ok(index.flush()?)
}

/// Compute the trailer checksums for `header` and `entries_digest`.
///
/// Returns `[entries_checksum, header_checksum]`. The entries checksum hashes
/// the header checksum followed by `entries_digest`, so splicing the header
/// and entries of two different indexes fails validation.
pub(super) fn trailer_checksums(header: &[u8], entries_digest: [u8; CHECKSUM_BYTES]) -> [[u8; CHECKSUM_BYTES]; 2] {
    let header_checksum = hash_bytes(header);
    [bound_entries_checksum(header_checksum, entries_digest), header_checksum]
}

fn bound_entries_checksum(header_checksum: [u8; CHECKSUM_BYTES], entries_digest: [u8; CHECKSUM_BYTES]) -> [u8; CHECKSUM_BYTES] {
    let mut both = [u8::default(); 2 * CHECKSUM_BYTES];
    both[..CHECKSUM_BYTES].copy_from_slice(&header_checksum);
    both[CHECKSUM_BYTES..].copy_from_slice(&entries_digest);
    hash_bytes(&both)
}

/// Read and verify the index trailer from `reader`.
///
/// Compares the stored checksums against `header_checksum` and
/// `entries_digest`.
pub(super) fn check_trailer(
    reader: &mut impl Read,
    header_checksum: [u8; CHECKSUM_BYTES],
    entries_digest: [u8; CHECKSUM_BYTES],
) -> Result<(), Error> {
    let mismatch = |detail| Err(Error::detailed(ErrorKind::InvalidIndex, detail));
    let mut stored_entries = [u8::default(); CHECKSUM_BYTES];
    read_index_exact(reader, &mut stored_entries)?;
    let mut stored_header = [u8::default(); CHECKSUM_BYTES];
    read_index_exact(reader, &mut stored_header)?;
    if stored_header != header_checksum {
        return mismatch(INDEX_HEADER_CHECKSUM_MISMATCH);
    }
    if stored_entries != bound_entries_checksum(header_checksum, entries_digest) {
        return mismatch(INDEX_ENTRIES_CHECKSUM_MISMATCH);
    }
    Ok(())
}

/// Encode the fixed index header.
pub(super) fn encode_header(
    source_len: u64,
    source_hash: [u8; HASH_BYTES],
    format: FormatOptions,
    limits: Limits,
    count: u64,
) -> [u8; FIXED_HEADER_BYTES] {
    // #[gamma::skip(literal.int_increment, reason = "the fixed fields cover and overwrite every output byte")]
    let mut output = [0; FIXED_HEADER_BYTES];
    let mut rest = output.as_mut_slice();
    for bytes in [
        MAGIC.as_slice(),
        &VERSION.to_le_bytes(),
        &source_len.to_le_bytes(),
        &source_hash,
        &encode_format(format),
        &(limits.max_record_bytes as u64).to_le_bytes(),
        &(limits.max_field_bytes as u64).to_le_bytes(),
        &(limits.max_fields as u64).to_le_bytes(),
        &count.to_le_bytes(),
    ] {
        let (field, tail) = rest.split_at_mut(bytes.len());
        field.copy_from_slice(bytes);
        rest = tail;
    }
    debug_assert_eq!(rest, [0_u8; 0], "encode_header must fill FIXED_HEADER_BYTES exactly");
    output
}

const DEFAULT_LIMITS_BYTES: [u8; 24] = {
    let mut out = [0; 24];
    let r = (Limits::DEFAULT.max_record_bytes as u64).to_le_bytes();
    let f = (Limits::DEFAULT.max_field_bytes as u64).to_le_bytes();
    let c = (Limits::DEFAULT.max_fields as u64).to_le_bytes();
    let mut i = 0;
    while i < 8 {
        out[i] = r[i];
        out[8 + i] = f[i];
        out[16 + i] = c[i];
        i += 1;
    }
    out
};

/// Decode the fixed index header.
pub(super) fn decode_header(header: &[u8; FIXED_HEADER_BYTES]) -> Result<IndexHeader, Error> {
    decode_header_as::<usize>(header)
}

fn decode_header_as<Size: TryFrom<u64>>(header: &[u8; FIXED_HEADER_BYTES]) -> Result<IndexHeader, Error>
where
    usize: From<Size>,
{
    const SOURCE_LEN_OFF: usize = 12;
    const HASH_OFF: usize = 20;
    const FORMAT_OFF: usize = HASH_OFF + HASH_BYTES;
    const LIMITS_OFF: usize = FORMAT_OFF + FORMAT_BYTES;
    const COUNT_OFF: usize = LIMITS_OFF + 24;
    const {
        assert!(COUNT_OFF + 8 == FIXED_HEADER_BYTES);
    }

    if &header[0..8] != MAGIC {
        return Err(Error::detailed(ErrorKind::InvalidIndex, INDEX_MAGIC_MISMATCH));
    }
    if u32::from_le_bytes([header[8], header[9], header[10], header[11]]) != VERSION {
        return Err(Error::detailed(ErrorKind::InvalidIndex, UNSUPPORTED_INDEX_VERSION));
    }
    let source_len = u64::from_le_bytes([
        header[SOURCE_LEN_OFF],
        header[SOURCE_LEN_OFF + 1],
        header[SOURCE_LEN_OFF + 2],
        header[SOURCE_LEN_OFF + 3],
        header[SOURCE_LEN_OFF + 4],
        header[SOURCE_LEN_OFF + 5],
        header[SOURCE_LEN_OFF + 6],
        header[SOURCE_LEN_OFF + 7],
    ]);
    // #[gamma::skip(literal.int_increment, reason = "copy_from_slice overwrites the complete source hash")]
    let mut source_hash = [0_u8; HASH_BYTES];
    source_hash.copy_from_slice(&header[HASH_OFF..FORMAT_OFF]);
    // #[gamma::skip(range.exclusive_to_inclusive, expr.increment, reason = "the following limits field guarantees one extra byte is in bounds; a longer slice only misses the default shortcut, and the decoder consumes exactly FORMAT_BYTES")]
    let format = &header[FORMAT_OFF..LIMITS_OFF];
    // #[gamma::skip(cond.always_false, reason = "the fallback decodes the same default format bytes; this branch only avoids decoding")]
    let format = if format == DEFAULT_CSV_FORMAT_BYTES.as_slice() {
        FormatOptions::CSV
    } else {
        decode_format_slice(format)?
    };
    // #[gamma::skip(range.exclusive_to_inclusive, expr.increment, reason = "the following count field guarantees one extra byte is in bounds; the fallback consumes exactly the first three u64 limits")]
    let limits = &header[LIMITS_OFF..COUNT_OFF];
    // #[gamma::skip(cond.always_false, reason = "the fallback decodes the same default limits bytes; this branch only avoids decoding")]
    let limits = if limits == DEFAULT_LIMITS_BYTES.as_slice() {
        Limits::DEFAULT
    } else {
        decode_limits_slice::<Size>(limits)?
    };
    let count = u64::from_le_bytes([
        header[COUNT_OFF],
        header[COUNT_OFF + 1],
        header[COUNT_OFF + 2],
        header[COUNT_OFF + 3],
        header[COUNT_OFF + 4],
        header[COUNT_OFF + 5],
        header[COUNT_OFF + 6],
        header[COUNT_OFF + 7],
    ]);
    Ok(IndexHeader {
        source_len,
        source_hash,
        format,
        limits,
        count,
    })
}

#[cold]
fn decode_format_slice(bytes: &[u8]) -> Result<FormatOptions, Error> {
    let mut cursor = Cursor::new(bytes);
    decode_format(&mut cursor)
}

#[cold]
fn decode_limits_slice<Size: TryFrom<u64>>(bytes: &[u8]) -> Result<Limits, Error>
where
    usize: From<Size>,
{
    let mut cursor = Cursor::new(bytes);
    decode_limits::<Size>(&mut cursor)
}

#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::large_enum_variant,
        reason = "both streaming hashers stay inline to avoid heap allocations during index I/O"
    )
)]
pub(super) enum Xxh3 {
    #[cfg(target_arch = "x86_64")]
    Avx2(xxh3::Avx2Xxh3),
    Fallback(FallbackXxh3),
}

impl Xxh3 {
    pub(super) fn new() -> Self {
        #[cfg(target_arch = "x86_64")]
        // #[gamma::skip(cond.always_false, reason = "both backends implement the same XXH3-128 digest; rejecting AVX2 changes only acceleration")]
        if let Some(hasher) = xxh3::Avx2Xxh3::new() {
            return Self::Avx2(hasher);
        }
        Self::Fallback(FallbackXxh3::new())
    }

    pub(super) fn update(&mut self, data: &[u8]) {
        match self {
            #[cfg(target_arch = "x86_64")]
            Self::Avx2(hasher) => hasher.update(data),
            Self::Fallback(hasher) => hasher.update(data),
        }
    }

    pub(super) fn digest128(&self) -> u128 {
        match self {
            #[cfg(target_arch = "x86_64")]
            Self::Avx2(hasher) => match hasher.digest128_long() {
                Ok(digest) => digest,
                Err(short) => xxh3_128(short),
            },
            Self::Fallback(hasher) => hasher.digest128(),
        }
    }
}

pub(super) fn hash_bytes(data: &[u8]) -> [u8; HASH_BYTES] {
    xxh3::try_xxh3_128_long(data).unwrap_or_else(|| xxh3_128(data)).to_le_bytes()
}

pub(super) fn read_index_exact(reader: &mut impl Read, output: &mut [u8]) -> Result<(), Error> {
    reader.read_exact(output).map_err(index_read_error)
}

pub(super) fn index_read_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        Error::detailed(ErrorKind::InvalidIndex, INDEX_TRUNCATED)
    } else {
        Error::from(error)
    }
}

pub(super) struct HashingReader<R> {
    inner: R,
    pub(super) hasher: Xxh3,
    pub(super) len: u64,
}

impl<R> HashingReader<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Xxh3::new(),
            len: 0,
        }
    }
}

impl<R: Read> Read for HashingReader<R> {
    // gamma::skip(fn_value.ok, reason = "returning a byte without consuming input makes read_exact and io::copy loop forever")
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > buf.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, READ_OVERRAN_BUFFER));
        }
        self.len = self
            .len
            .checked_add(read as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, SOURCE_LENGTH_OVERFLOW))?;
        self.hasher.update(&buf[..read]);
        Ok(read)
    }
}

fn encode_format(format: FormatOptions) -> [u8; FORMAT_BYTES] {
    let dialect = format.dialect;
    let [ending_tag, ending_byte] = match dialect.record_ending() {
        RecordEnding::Newline => [0, 0],
        RecordEnding::Byte(byte) => [1, byte],
        RecordEnding::CrLf => [2, 0],
    };
    let [escape_tag, escape_byte] = match dialect.escape() {
        Escape::DoubleQuote => [0, 0],
        Escape::Backslash(byte) => [1, byte],
        Escape::Mysql => [2, 0],
        Escape::Unquoted(byte) => [3, byte],
    };
    let [comment_tag, comment_byte] = dialect.comment().map_or([0, 0], |byte| [1, byte]);
    let [syntax_tag, syntax_bits] = match format.syntax {
        Syntax::Strict => [0, 0],
        Syntax::Compatible(rules) => [1, rules.bits()],
    };
    // #[gamma::skip(literal.int_increment, reason = "the fixed options and both complete tail slots overwrite every byte")]
    let mut output = [0; FORMAT_BYTES];
    let (fixed, tails) = output.split_at_mut(17);
    fixed.copy_from_slice(&[
        dialect.delimiter(),
        dialect.quote(),
        ending_tag,
        ending_byte,
        escape_tag,
        escape_byte,
        comment_tag,
        comment_byte,
        format.trim.bits(),
        u8::from(format.blank_records == BlankRecords::Skip),
        match format.read_bom {
            ReadBom::Detect => 0,
            ReadBom::Preserve => 1,
            ReadBom::Reject => 2,
        },
        u8::from(format.write_bom == WriteBom::Emit),
        syntax_tag,
        syntax_bits,
        match format.nulls {
            Nulls::None => 0,
            Nulls::PostgresCsv => 1,
            Nulls::Mysql => 2,
        },
        match format.quoting {
            Quoting::Necessary => 0,
            Quoting::Always => 1,
            Quoting::Never => 2,
            Quoting::NonNumeric => 3,
            Quoting::Raw => 4,
        },
        u8::from(format.skip_initial_space),
    ]);
    for (stored, tail) in tails
        .as_chunks_mut::<{ 1 + Tail::MAX }>()
        .0
        .iter_mut()
        .zip([dialect.delimiter_tail(), dialect.ending_tail()])
    {
        let (len, bytes) = tail.parts();
        stored[0] = len;
        stored[1..].copy_from_slice(&bytes);
    }
    output
}

const DEFAULT_CSV_FORMAT_BYTES: [u8; FORMAT_BYTES] = {
    let mut bytes = [0; FORMAT_BYTES];
    bytes[0] = b',';
    bytes[1] = b'"';
    bytes[8] = Whitespace::NONE.bits();
    bytes
};

fn decode_format(cursor: &mut Cursor<'_>) -> Result<FormatOptions, Error> {
    let invalid = |msg: &'static str| Error::detailed(ErrorKind::InvalidIndex, msg);
    let dialect = decode_dialect(cursor)?;
    let trim = Whitespace::from_bits(cursor.byte()?).ok_or_else(|| invalid("unknown trim encoding"))?;
    let blank_records = match cursor.byte()? {
        0 => BlankRecords::Preserve,
        1 => BlankRecords::Skip,
        _ => return Err(invalid("unknown blank-record encoding")),
    };
    let read_bom = match cursor.byte()? {
        0 => ReadBom::Detect,
        1 => ReadBom::Preserve,
        2 => ReadBom::Reject,
        _ => return Err(invalid("unknown read BOM encoding")),
    };
    let write_bom = match cursor.byte()? {
        0 => WriteBom::Omit,
        1 => WriteBom::Emit,
        _ => return Err(invalid("unknown write BOM encoding")),
    };
    let syntax = match (cursor.byte()?, cursor.byte()?) {
        (0, _) => Syntax::Strict,
        (1, flags) => Syntax::Compatible(Recovery::from_bits(flags).ok_or_else(|| invalid("unknown recovery rule encoding"))?),
        _ => return Err(invalid("unknown syntax mode encoding")),
    };
    let nulls = match cursor.byte()? {
        0 => Nulls::None,
        1 => Nulls::PostgresCsv,
        2 => Nulls::Mysql,
        _ => return Err(invalid("unknown NULL policy encoding")),
    };
    let quoting = match cursor.byte()? {
        0 => Quoting::Necessary,
        1 => Quoting::Always,
        2 => Quoting::Never,
        3 => Quoting::NonNumeric,
        4 => Quoting::Raw,
        _ => return Err(invalid("unknown quote policy encoding")),
    };
    let skip_initial_space = match cursor.byte()? {
        0 => false,
        1 => true,
        _ => return Err(invalid("unknown initial-space encoding")),
    };
    let dialect = dialect.tails(decode_tail(cursor)?, decode_tail(cursor)?)?;
    let format = FormatOptions::from_dialect(dialect)
        .trim(trim)
        .blank_records(blank_records)
        .read_bom(read_bom)
        .write_bom(write_bom)
        .syntax(syntax)
        .nulls(nulls)
        .quoting(quoting)
        .initial_space(if skip_initial_space {
            InitialSpace::Skip
        } else {
            InitialSpace::Preserve
        });
    format
        .validate()
        .map_err(|error| Error::detailed(ErrorKind::InvalidIndex, error.to_string()))?;
    Ok(format)
}

fn decode_tail(cursor: &mut Cursor<'_>) -> Result<Tail, Error> {
    let len = cursor.byte()?;
    // #[gamma::skip(literal.int_increment, reason = "copy_from_slice overwrites the entire tail before validation")]
    let mut bytes = [0; Tail::MAX];
    bytes.copy_from_slice(cursor.take(Tail::MAX)?);
    if bytes
        .get(usize::from(len)..)
        .is_none_or(|padding| padding.iter().any(|&byte| byte != 0))
    {
        return Err(Error::detailed(ErrorKind::InvalidIndex, "invalid separator tail encoding"));
    }
    Ok(Tail::from_parts(len, bytes))
}

fn decode_dialect(cursor: &mut Cursor<'_>) -> Result<Dialect, Error> {
    let delimiter = cursor.byte()?;
    let quote = cursor.byte()?;
    let record_ending = match (cursor.byte()?, cursor.byte()?) {
        (0, _) => RecordEnding::Newline,
        (1, byte) => RecordEnding::Byte(byte),
        (2, _) => RecordEnding::CrLf,
        _ => {
            return Err(Error::detailed(ErrorKind::InvalidIndex, "unknown record_ending encoding"));
        }
    };
    let escape = match (cursor.byte()?, cursor.byte()?) {
        (0, _) => Escape::DoubleQuote,
        (1, byte) => Escape::Backslash(byte),
        (2, _) => Escape::Mysql,
        (3, byte) => Escape::Unquoted(byte),
        _ => {
            return Err(Error::detailed(ErrorKind::InvalidIndex, "unknown escape encoding"));
        }
    };
    let comment = match (cursor.byte()?, cursor.byte()?) {
        (0, _) => None,
        (1, byte) => Some(byte),
        _ => {
            return Err(Error::detailed(ErrorKind::InvalidIndex, "unknown comment encoding"));
        }
    };
    let dialect = Dialect::new(delimiter, quote, record_ending, escape)
        .map_err(|error| Error::detailed(ErrorKind::InvalidIndex, error.to_string()))?;
    comment.map_or(Ok(dialect), |comment| {
        dialect
            .with_comment(comment)
            .map_err(|error| Error::detailed(ErrorKind::InvalidIndex, error.to_string()))
    })
}

fn decode_limits<Size: TryFrom<u64>>(cursor: &mut Cursor<'_>) -> Result<Limits, Error>
where
    usize: From<Size>,
{
    let max_record_bytes = usize::from(narrow::<Size>(cursor.u64()?, RECORD_LIMIT_NOT_USIZE)?);
    let max_field_bytes = usize::from(narrow::<Size>(cursor.u64()?, FIELD_LIMIT_NOT_USIZE)?);
    let max_fields = usize::from(narrow::<Size>(cursor.u64()?, FIELD_COUNT_LIMIT_NOT_USIZE)?);
    Ok(Limits::new(max_record_bytes, max_field_bytes, max_fields))
}

struct Cursor<'bytes> {
    bytes: &'bytes [u8],
    location: usize,
}

impl<'bytes> Cursor<'bytes> {
    const fn new(bytes: &'bytes [u8]) -> Self {
        Self { bytes, location: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'bytes [u8], Error> {
        let end = self
            .location
            .checked_add(len)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_CURSOR_OVERFLOW))?;
        let bytes = self
            .bytes
            .get(self.location..end)
            .ok_or_else(|| Error::detailed(ErrorKind::InvalidIndex, INDEX_TRUNCATED))?;
        self.location = end;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    #[cfg(test)]
    fn u32(&mut self) -> Result<u32, Error> {
        let mut bytes = [u8::default(); 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        let mut bytes = [u8::default(); 8];
        bytes.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(bytes))
    }

    #[cfg(test)]
    fn array_16(&mut self) -> Result<[u8; HASH_BYTES], Error> {
        let mut bytes = [u8::default(); HASH_BYTES];
        bytes.copy_from_slice(self.take(HASH_BYTES)?);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Error as StdIoError, ErrorKind as StdIoErrorKind};

    use super::*;

    #[test]
    fn narrowing_preserves_the_platform_limit_and_reports_the_index_field() {
        assert_eq!(narrow::<u8>(255, RECORD_COUNT_NOT_USIZE).unwrap(), 255);
        assert_eq!(narrow::<u8>(0, RECORD_COUNT_NOT_USIZE).unwrap(), 0);
        let error = narrow::<u8>(256, RECORD_COUNT_NOT_USIZE).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), RECORD_COUNT_NOT_USIZE);
        assert_eq!(narrow::<usize>(usize::MAX as u64, RECORD_COUNT_NOT_USIZE).unwrap(), usize::MAX);
    }

    #[test]
    fn nondefault_format_tags_have_stable_wire_bytes() {
        let base = [44, 34, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let cases: &[(FormatOptions, &[(usize, u8)])] = &[
            (FormatOptions::CSV.delimiter(b';'), &[(0, 59)]),
            (FormatOptions::CSV.quote(b'\''), &[(1, 39)]),
            (FormatOptions::CSV.record_ending(RecordEnding::Byte(b'|')), &[(2, 1), (3, 124)]),
            (FormatOptions::CSV.record_ending(RecordEnding::CrLf), &[(2, 2)]),
            (FormatOptions::CSV.escape(Escape::Backslash(b'\\')), &[(4, 1), (5, 92)]),
            (FormatOptions::CSV.escape(Escape::Mysql).quoting(Quoting::Never), &[(4, 2), (15, 2)]),
            (
                FormatOptions::CSV.escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never),
                &[(4, 3), (5, 92), (15, 2)],
            ),
            (FormatOptions::CSV.comment(Some(b'#')), &[(6, 1), (7, 35)]),
            (FormatOptions::CSV.trim(Whitespace::NONE.unquoted_only()), &[(8, 0)]),
            (FormatOptions::CSV.trim(Whitespace::FIELDS.unquoted_only()), &[(8, 1)]),
            (FormatOptions::CSV.trim(Whitespace::HEADERS.unquoted_only()), &[(8, 2)]),
            (FormatOptions::CSV.trim(Whitespace::ALL.unquoted_only()), &[(8, 3)]),
            (FormatOptions::CSV.trim(Whitespace::FIELDS), &[(8, 5)]),
            (FormatOptions::CSV.trim(Whitespace::HEADERS), &[(8, 6)]),
            (FormatOptions::CSV.trim(Whitespace::ALL), &[(8, 7)]),
            (FormatOptions::CSV.blank_records(BlankRecords::Skip), &[(9, 1)]),
            (FormatOptions::CSV.read_bom(ReadBom::Preserve), &[(10, 1)]),
            (FormatOptions::CSV.read_bom(ReadBom::Reject), &[(10, 2)]),
            (FormatOptions::CSV.write_bom(WriteBom::Emit), &[(11, 1)]),
            (
                FormatOptions::CSV
                    .syntax(Syntax::Compatible(Recovery::NONE))
                    .quoting(Quoting::Never),
                &[(12, 1), (15, 2)],
            ),
            (
                FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::QUOTING)),
                &[(12, 1), (13, 1)],
            ),
            (
                FormatOptions::CSV
                    .syntax(Syntax::Compatible(Recovery::UNQUOTED_QUOTES))
                    .quoting(Quoting::Never),
                &[(12, 1), (13, 2), (15, 2)],
            ),
            (
                FormatOptions::CSV
                    .syntax(Syntax::Compatible(Recovery::ANY_BACKSLASH_ESCAPE))
                    .quoting(Quoting::Never),
                &[(12, 1), (13, 4), (15, 2)],
            ),
            (
                FormatOptions::CSV
                    .syntax(Syntax::Compatible(Recovery::TRAILING_WHITESPACE_AFTER_QUOTE))
                    .quoting(Quoting::Never),
                &[(12, 1), (13, 8), (15, 2)],
            ),
            (
                FormatOptions::CSV.syntax(Syntax::Compatible(Recovery::PERMISSIVE)),
                &[(12, 1), (13, 15)],
            ),
            (FormatOptions::CSV.nulls(Nulls::PostgresCsv), &[(14, 1)]),
            (FormatOptions::CSV.nulls(Nulls::Mysql), &[(14, 2)]),
            (FormatOptions::CSV.quoting(Quoting::Always), &[(15, 1)]),
            (FormatOptions::CSV.quoting(Quoting::Never), &[(15, 2)]),
            (FormatOptions::CSV.quoting(Quoting::NonNumeric), &[(15, 3)]),
            (FormatOptions::CSV.quoting(Quoting::Raw), &[(15, 4)]),
            (FormatOptions::CSV.initial_space(InitialSpace::Skip), &[(16, 1)]),
        ];
        for &(format, changes) in cases {
            let mut expected = base;
            for &(offset, byte) in changes {
                expected[offset] = byte;
            }
            assert_eq!(encode_format(format), expected, "{format:?}");
            assert_eq!(decode_format(&mut Cursor::new(&expected)).unwrap(), format);
        }
        #[cfg(any(test, feature = "multibyte"))]
        {
            let format = FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"<>");
            let expected = [124, 34, 1, 60, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 1, 124, 0, 0, 1, 62, 0, 0];
            assert_eq!(encode_format(format), expected);
            assert_eq!(decode_format(&mut Cursor::new(&expected)).unwrap(), format);
        }
    }

    /// Yields `Interrupted` before each of its chunks, the way a reader
    /// interrupted by a signal does.
    struct InterruptingReader {
        chunks: Vec<&'static [u8]>,
        interrupt_next: bool,
    }

    impl Read for InterruptingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(StdIoError::from(StdIoErrorKind::Interrupted));
            }
            let Some(chunk) = self.chunks.first() else {
                return Ok(0);
            };
            let n = chunk.len().min(buf.len());
            buf[..n].copy_from_slice(&chunk[..n]);
            if n == chunk.len() {
                self.chunks.remove(0);
                self.interrupt_next = true;
            } else {
                self.chunks[0] = &chunk[n..];
            }
            Ok(n)
        }
    }

    /// `Interrupted` is not a failure — the read simply has to be reissued.
    /// Treating it as one would make a signal during index verification look
    /// like a corrupt index, so the digest must come out identical to the one
    /// an uninterrupted reader produces over the same bytes.
    #[test]
    fn an_interrupted_read_is_retried_rather_than_reported() {
        let payload: &[u8] = b"the quick brown fox jumps over the lazy dog";

        let mut reader = InterruptingReader {
            chunks: vec![&payload[..10], &payload[10..25], &payload[25..]],
            interrupt_next: true,
        };
        let mut actual = vec![0; payload.len()];
        read_index_exact(&mut reader, &mut actual).expect("interrupted reads must be retried");

        assert_eq!(actual, payload);
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(StdIoError::from(StdIoErrorKind::PermissionDenied))
        }
    }

    /// The counterpart: an error that is *not* `Interrupted` is a genuine
    /// failure and must surface. Retrying it would spin forever on a reader
    /// that keeps failing, turning an unreadable index into a hang.
    #[test]
    fn a_real_io_error_is_reported_rather_than_retried() {
        let error = read_index_exact(&mut FailingReader, &mut [0; 64]).expect_err("a real io error must surface");
        assert_eq!(error.kind(), ErrorKind::Io(StdIoErrorKind::PermissionDenied));
    }

    #[test]
    fn hashing_reader_checks_overreported_reads_and_preserves_its_digest_on_failure() {
        struct Reader {
            overrun: bool,
            input: &'static [u8],
        }

        impl Read for Reader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.overrun { Ok(buf.len() + 1) } else { self.input.read(buf) }
            }
        }

        let mut reader = HashingReader::new(Reader {
            overrun: true,
            input: b"ab",
        });
        let empty_digest = reader.hasher.digest128();
        let mut buffer = [0; 2];
        let error = reader.read(&mut buffer).expect_err("overreported read");
        assert_eq!(error.kind(), StdIoErrorKind::InvalidData);
        assert_eq!(error.to_string(), READ_OVERRAN_BUFFER);
        assert_eq!(reader.len, 0);
        assert_eq!(reader.hasher.digest128(), empty_digest);

        reader.inner.overrun = false;
        assert_eq!(reader.read(&mut buffer).expect("valid read"), 2);
        assert_eq!(buffer, *b"ab");
        assert_eq!(reader.len, 2);
        let digest = reader.hasher.digest128();
        assert_eq!(reader.read(&mut buffer).expect("end of input"), 0);
        assert_eq!(reader.hasher.digest128(), digest);

        reader.inner.input = b"c";
        reader.len = u64::MAX;
        let error = reader.read(&mut buffer).expect_err("length overflow");
        assert_eq!(error.to_string(), SOURCE_LENGTH_OVERFLOW);
        assert_eq!(reader.len, u64::MAX);
        assert_eq!(reader.hasher.digest128(), digest);
    }

    #[test]
    fn hashing_reader_rejects_a_running_length_that_overflows_u64() {
        // Reaching this overflow through genuine reads would require
        // streaming past `u64::MAX` bytes, which is not practical to
        // exercise. Constructing the accumulator right at the boundary lets
        // one small read trigger the same `checked_add` failure directly.
        let mut reader = HashingReader::new(&b"12345678"[..]);
        reader.len = u64::MAX - 3;
        let mut buffer = [0; 8];
        let error = reader.read(&mut buffer).expect_err("a length overflowing u64 must be rejected");
        assert_eq!(error.kind(), StdIoErrorKind::InvalidData);
        assert_eq!(error.to_string(), "source length exceeds u64");
    }

    #[test]
    fn first_entry_boundaries_are_exact() {
        check_first_entry(0, 1, 1).expect("the only byte starts a valid record");
        let offset_error = check_first_entry(1, 1, 1).expect_err("offset at source length is out of bounds");
        assert_eq!(offset_error.kind(), ErrorKind::InvalidIndex);
        assert!(offset_error.to_string().contains(RECORD_OFFSET_EXCEEDS_SOURCE), "{offset_error}");
        let line_error = check_first_entry(0, 0, 1).expect_err("zero physical line is invalid");
        assert_eq!(line_error.kind(), ErrorKind::InvalidIndex);
        assert!(line_error.to_string().contains(RECORD_LINES_INVALID), "{line_error}");
    }

    #[test]
    fn reading_one_missing_byte_is_truncation() {
        let error = read_index_exact(&mut &b""[..], &mut [0; 1]).expect_err("zero bytes cannot satisfy a one-byte read");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains("index is truncated"), "{error}");
    }

    #[test]
    fn avx2_xxh3_matches_reference_across_lengths_and_chunkings() {
        let mut data = vec![0u8; 65_536];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        for byte in &mut data {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *byte = (state >> 56) as u8;
        }

        let test_lens = [
            0, 1, 16, 63, 64, 65, 128, 240, 241, 255, 256, 257, 300, 320, 511, 512, 513, 1023, 1024, 1025, 1087, 1088, 1089, 2048, 2049,
            4096, 8192, 65_536,
        ];
        // Miri retains stripe, block, and streaming-buffer boundaries without the exhaustive length sweep.
        let lengths = (0..=4096)
            .chain([4097, 8191, 8192, 8193, 16_384, 32_768, 52_000, 65_535, 65_536])
            .filter(|&len| !cfg!(miri) || (len <= 4096 && test_lens.contains(&len)));
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            matches!(Xxh3::new(), Xxh3::Avx2(_)),
            xxh3::avx2_xxh3_available(),
            "Xxh3::new() must select the AVX2 backend whenever AVX2 is available"
        );
        #[cfg(not(target_arch = "x86_64"))]
        assert!(matches!(Xxh3::new(), Xxh3::Fallback(_)));

        for len in lengths {
            let slice = &data[..len];
            let expected = xxh3_128(slice).to_le_bytes();
            assert_eq!(hash_bytes(slice), expected, "one-shot mismatch at len={len}");

            let mut single = Xxh3::new();
            single.update(slice);
            assert_eq!(
                single.digest128().to_le_bytes(),
                expected,
                "single-update streaming mismatch at len={len}"
            );
        }

        // Varied streaming chunk sizes across key block/stripe boundaries.
        let chunk_sizes: &[usize] = if cfg!(miri) {
            &[1, 63, 64, 65, 256, 257, 1024]
        } else {
            &[1, 7, 13, 63, 64, 65, 100, 192, 240, 255, 256, 257, 300, 1024, 4096]
        };
        for &len in &test_lens {
            if cfg!(miri) && len > 4096 {
                continue;
            }
            let slice = &data[..len];
            let expected = xxh3_128(slice);
            for &chunk in chunk_sizes {
                let mut h = Xxh3::new();
                for part in slice.chunks(chunk) {
                    h.update(part);
                }
                assert_eq!(h.digest128(), expected, "chunked streaming mismatch at len={len} chunk={chunk}");
            }
            // Mixed chunk sizes (alternating small and large)
            let mut h = Xxh3::new();
            let mut pos = 0;
            let pattern = [17, 257, 3, 500, 64, 129, 1025, 1, 255];
            let mut idx = 0;
            while pos < slice.len() {
                let take = pattern[idx % pattern.len()].min(slice.len() - pos);
                h.update(&slice[pos..pos + take]);
                pos += take;
                idx += 1;
            }
            assert_eq!(h.digest128(), expected, "mixed-chunk streaming mismatch at len={len}");
        }
    }

    /// The blocks may run anywhere from one byte per entry to sixteen, and not
    /// one byte past either end.
    #[test]
    fn a_block_layout_holds_its_length_between_the_narrowest_and_widest_entries() {
        let fixed = (FIXED_HEADER_BYTES + TRAILER_BYTES) as u64;
        // 65 records: two blocks, 63 entries in the first and none in the second.
        let narrowest = 2 * 17 + 63;
        let widest = 2 * 17 + 63 * 16;
        let directory = 2 * 8;
        for blocks_len in [narrowest, widest] {
            let layout = Layout::of(65, fixed + directory + blocks_len).expect("layout");
            assert_eq!(layout.blocks_len, blocks_len);
            assert_eq!(layout.entries_len, blocks_len + directory);
        }
        for blocks_len in [narrowest - 1, widest + 1] {
            let error = Layout::of(65, fixed + directory + blocks_len).expect_err("a length no widths produce");
            assert!(error.to_string().contains(LOCATION_TABLE_LENGTH_MISMATCH), "{error}");
        }
        assert_eq!(
            Layout::of(0, fixed).expect("empty"),
            Layout {
                entries_len: 0,
                blocks_len: 0
            }
        );
        Layout::of(1, fixed + 16).expect_err("a block without its entries");
        Layout::of(1, 3).expect_err("shorter than the fixed sections");
        let error = Layout::of(u64::MAX, u64::MAX).expect_err("overflow");
        assert!(error.to_string().contains(INDEX_LENGTH_OVERFLOW), "{error}");
    }

    #[test]
    fn versions_adjacent_to_the_current_one_are_rejected() {
        let mut header = encode_header(1, [3; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 0);

        for version in [VERSION - 1, VERSION + 1] {
            header[8..12].copy_from_slice(&version.to_le_bytes());
            let Err(error) = decode_header(&header) else {
                panic!("unsupported adjacent version")
            };
            assert!(error.to_string().contains("unsupported index version"), "{error}");
        }
    }

    #[cfg(any(test, feature = "multibyte"))]
    #[test]
    fn format_round_trip_preserves_every_separator_tail_byte() {
        let format = FormatOptions::CSV.delimiter_sequence(b"|~!?").record_ending_sequence(b"@#$%");
        let header = encode_header(17, [9; HASH_BYTES], format, Limits::new(31, 17, 5), 3);
        let decoded = decode_header(&header).expect("multi-byte header decodes");
        assert_eq!(decoded.format, format);
        assert_eq!(decoded.limits, Limits::new(31, 17, 5));
        assert_eq!(decoded.source_len, 17);
        assert_eq!(decoded.source_hash, [9; HASH_BYTES]);
        assert_eq!(decoded.count, 3);
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn entry_location_rejects_offsets_that_do_not_fit_usize_as_invalid_index() {
        let offset = u64::from(u32::MAX) + 1;
        let error = entry_location(offset, 1, offset + 1, 0).expect_err("an offset above usize::MAX must be rejected");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(
            error
                .to_string()
                .contains("record offset does not fit this platform's address width"),
            "{error}"
        );
    }

    /// The line guard is the one `check_entry` arm no stored-index test can
    /// reach: swapping two whole entries moves their offsets out of order too,
    /// and the offset check runs first, so it is what rejects them. Calling
    /// `check_entry` directly with a *valid* increasing offset is the only way
    /// to make the line arm the one that fires.
    ///
    /// The entry has no predecessor, which isolates `line == 0` from the
    /// decreasing-line half of the same condition: with a predecessor, a zero
    /// line is also a decreasing one, and either half would reject it.
    #[test]
    fn a_zero_record_line_is_rejected() {
        let error = check_entry(16, 0, 4096, None, None).expect_err("physical lines are numbered from one, so zero is not a valid line");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(
            error.to_string().contains("record lines are not valid and nondecreasing"),
            "the line arm must be what rejects this, not the offset arm: {error}"
        );
    }

    /// Nondecreasing rather than strictly increasing: physical lines advance
    /// on LF bytes, so multiple records share one physical line under non-LF
    /// record endings such as `RecordEnding::Byte(b'\r')`. Equal lines are
    /// valid and only a decrease is corruption.
    #[test]
    fn a_decreasing_record_line_is_rejected_but_an_equal_one_is_not() {
        check_entry(16, 7, 4096, Some(0), Some(7)).expect("records sharing a physical line are ordinary, not corrupt");

        let error = check_entry(16, 6, 4096, Some(0), Some(7)).expect_err("a line before its predecessor's cannot describe a later record");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(RECORD_LINES_INVALID), "{error}");
    }

    #[test]
    fn an_offset_that_does_not_pass_its_predecessor_is_rejected() {
        for offset in [15, 16] {
            let error = check_entry(offset, 8, 4096, Some(16), Some(7)).expect_err("record offsets must strictly increase");
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains(RECORD_OFFSETS_NOT_INCREASING), "{error}");
        }
    }

    #[test]
    fn an_entry_location_must_lie_inside_the_source() {
        assert_eq!(
            entry_location(0, 7, 1, 11).expect("the only byte in a 1-byte source is addressable"),
            Location {
                byte: 0,
                line: 7,
                record: 11,
                field: 0,
            }
        );
        assert_eq!(
            entry_location(99, 4, 100, 3).expect("the last source byte is addressable"),
            Location {
                byte: 99,
                line: 4,
                record: 3,
                field: 0,
            }
        );
        let error = entry_location(100, 4, 100, 3).expect_err("one past the end of the source");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(RECORD_OFFSET_EXCEEDS_SOURCE), "{error}");
        assert_eq!(record_out_of_range(10).kind(), ErrorKind::RecordOutOfRange { record: 10 });
    }

    #[test]
    fn opening_a_parser_at_an_entry_reports_seek_failures_and_source_mismatches() {
        /// Succeeds for its first `successes` seeks, each reporting a
        /// 10-byte stream, then fails.
        struct FlakySeek {
            successes: u32,
        }

        impl Read for FlakySeek {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Ok(0)
            }
        }

        impl Seek for FlakySeek {
            fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
                if self.successes == 0 {
                    return Err(StdIoError::from(StdIoErrorKind::BrokenPipe));
                }
                self.successes -= 1;
                Ok(10)
            }
        }

        let open = |successes, source_len| {
            io_parser_at(
                FlakySeek { successes },
                source_len,
                FormatOptions::CSV,
                Limits::DEFAULT,
                Location::START,
            )
            .map(drop)
            .map_err(|error| error.kind())
        };
        // The length probe fails, then the rewind after it.
        assert_eq!(open(0, 10), Err(ErrorKind::Io(StdIoErrorKind::BrokenPipe)));
        assert_eq!(open(1, 10), Err(ErrorKind::Io(StdIoErrorKind::BrokenPipe)));
        assert_eq!(open(5, 20), Err(ErrorKind::SourceMismatch));

        let error = io_parser_at(
            io::Cursor::new(b"a,b\n1,2\n"),
            8,
            FormatOptions::CSV,
            Limits::DEFAULT,
            Location {
                byte: 0,
                line: 1,
                record: 0,
                field: 1,
            },
        )
        .expect_err("an index position always starts a record");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.location().field, 1);
    }

    #[test]
    fn a_header_with_the_wrong_magic_is_rejected() {
        let mut header = encode_header(100, [1; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, 5);
        decode_header(&header).expect("the header round-trips");

        header[0] = b'X';
        let Err(error) = decode_header(&header) else {
            panic!("a header with the wrong magic decoded")
        };
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(INDEX_MAGIC_MISMATCH), "{error}");
    }

    fn encoded_csv_format() -> [u8; FORMAT_BYTES] {
        encode_format(FormatOptions::CSV)
    }

    fn decode_format_error(bytes: &[u8]) -> Error {
        decode_format(&mut Cursor::new(bytes)).expect_err("the format bytes are invalid")
    }

    #[test]
    fn each_unknown_format_encoding_is_rejected_by_name() {
        let valid = encoded_csv_format();
        assert_eq!(valid.len(), FORMAT_BYTES);
        assert_eq!(
            decode_format(&mut Cursor::new(&valid)).expect("the encoding round-trips"),
            FormatOptions::CSV
        );

        // Bytes 0 and 1 are the delimiter and quote; each pair after them is
        // a tag and its byte.
        let cases: [(&[(usize, u8)], &str); 12] = [
            (&[(2, 99)], "unknown record_ending encoding"),
            (&[(4, 99)], "unknown escape encoding"),
            (&[(6, 99)], "unknown comment encoding"),
            (&[(8, 0xFF)], "unknown trim encoding"),
            (&[(9, 99)], "unknown blank-record encoding"),
            (&[(10, 99)], "unknown read BOM encoding"),
            (&[(11, 99)], "unknown write BOM encoding"),
            (&[(12, 99)], "unknown syntax mode encoding"),
            (&[(12, 1), (13, 0xFF)], "unknown recovery rule encoding"),
            (&[(14, 99)], "unknown NULL policy encoding"),
            (&[(15, 99)], "unknown quote policy encoding"),
            (&[(16, 99)], "unknown initial-space encoding"),
        ];
        for (patch, message) in cases {
            let mut bytes = valid;
            for &(index, byte) in patch {
                bytes[index] = byte;
            }
            let error = decode_format_error(&bytes);
            assert_eq!(error.kind(), ErrorKind::InvalidIndex, "{message}");
            assert!(error.to_string().contains(message), "{message}: {error}");
        }
    }

    #[test]
    fn a_decoded_format_must_still_be_a_valid_dialect() {
        let valid = encoded_csv_format();
        let cases: [(&[(usize, u8)], &str); 2] = [(&[(1, b',')], "delimiter and quote"), (&[(6, 1), (7, b',')], "comment")];
        for (patch, what) in cases {
            let mut bytes = valid;
            for &(index, byte) in patch {
                bytes[index] = byte;
            }
            assert_eq!(decode_format_error(&bytes).kind(), ErrorKind::InvalidIndex, "{what}");
        }
    }

    #[test]
    fn a_decoded_format_rejects_invalid_tail_storage_and_format_options() {
        for (byte, value) in [(17, u8::MAX), (18, 1)] {
            let mut encoded = encoded_csv_format();
            encoded[byte] = value;
            assert_eq!(decode_format_error(&encoded).kind(), ErrorKind::InvalidIndex);
        }

        let encoded = encode_format(FormatOptions::CSV.nulls(Nulls::PostgresCsv).quoting(Quoting::Raw));
        assert_eq!(decode_format_error(&encoded).kind(), ErrorKind::InvalidIndex);
    }

    #[test]
    fn every_truncated_format_encoding_is_reported_as_truncation() {
        let valid = encoded_csv_format();
        for len in 0..valid.len() {
            let error = decode_format_error(&valid[..len]);
            assert_eq!(error.kind(), ErrorKind::InvalidIndex, "{len}");
            assert!(error.to_string().contains(INDEX_TRUNCATED), "{len}: {error}");
        }
    }

    #[test]
    fn a_failed_cursor_read_consumes_nothing_and_an_overflowing_take_is_reported() {
        let mut cursor = Cursor::new(&[1, 2]);
        assert_eq!(cursor.byte().expect("one byte"), 1);
        let errors = [
            cursor.u32().expect_err("three bytes short"),
            cursor.u64().expect_err("seven bytes short"),
            cursor.array_16().expect_err("fifteen bytes short"),
        ];
        for error in errors {
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains(INDEX_TRUNCATED), "{error}");
        }
        assert_eq!(cursor.byte().expect("the second byte is still there"), 2);

        let error = cursor.take(usize::MAX).expect_err("the end of the take overflows usize");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(INDEX_CURSOR_OVERFLOW), "{error}");
    }
}
