// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Process snapshot capture, source registration, and encoding.
//!
//! The decoder accepts only snapshot format 13. To decode format 12 captures,
//! use an earlier version of seismograph that supports format 12.

mod symbols;
/// Controlled snapshot construction for tests.
#[cfg(any(test, feature = "test-util"))]
pub mod test_util;
mod wire;

#[cfg(not(miri))]
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};
use std::{fmt, ptr};

#[cfg(not(miri))]
use flate2::Compression;
#[cfg(not(miri))]
use flate2::read::ZlibDecoder;
#[cfg(not(miri))]
use flate2::write::ZlibEncoder;
pub use symbols::Symbol;

#[cfg(miri)]
use self::decompress_body_miniz as decompress_body;
use crate::Error;
use crate::recorder::event::{EventClock, Events};
use crate::recorder::{self, SuppressionGuard};
use crate::system::SystemSlice;

const MAGIC: [u8; 8] = *b"SEISMOG\0";
const FORMAT_VERSION: u16 = 13;
const HEADER_LEN: usize = 12;
const MAX_DECOMPRESSION_RATIO: usize = 1_024;

static SOURCES: AtomicPtr<Source> = AtomicPtr::new(ptr::null_mut());

/// Treatment of recorder event buffers after a snapshot captures them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum EventBufferDisposition {
    /// Keeps retained events and active-thread backing buffers.
    ///
    /// Buffers belonging to exited threads are released after capture.
    #[default]
    Retain,
    /// Discards retained events after capture while keeping active-thread buffers for reuse.
    Clear,
    /// Discards retained events after capture and releases active-thread buffers,
    /// then restores the previous recording policies (including enabled classes).
    Release,
    /// Captures events, disables all six recording classes, and releases their buffers.
    ///
    /// Unlike `Release`, recording is not resumed. Source or encoding failures
    /// after recorder cleanup do not undo the stop.
    /// A timeout before cleanup restores prior policies; a timeout during release
    /// leaves recording disabled and may leave some buffers allocated.
    Stop,
}

/// Options controlling snapshot capture and recorder cleanup.
///
/// Destructive buffer dispositions take effect after runtime events are copied.
/// A later source-capture or encoding error does not restore discarded buffers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SnapshotOptions {
    /// Treatment applied to event buffers after their contents are captured.
    pub event_buffers: EventBufferDisposition,
}

impl SnapshotOptions {
    /// Creates default options that retain events and active-thread buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            event_buffers: EventBufferDisposition::Retain,
        }
    }

    /// Sets the event-buffer disposition.
    #[must_use]
    pub const fn event_buffers(mut self, disposition: EventBufferDisposition) -> Self {
        self.event_buffers = disposition;
        self
    }
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// Stable identity of a snapshot source.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
#[non_exhaustive]
pub struct SourceId(u64);

impl SourceId {
    /// Tries to create a source identity from its stable numeric representation.
    #[must_use]
    pub const fn from_raw(value: u64) -> Option<Self> {
        if value == 0 { None } else { Some(Self(value)) }
    }

    /// Creates a source identity from a stable numeric value.
    ///
    /// # Panics
    ///
    /// Panics when `value` is zero, which is reserved for the absence of a source.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        assert!(value != 0, "a seismograph source ID must be nonzero");
        Self(value)
    }

    /// Returns the numeric identity.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A process-lifetime source of point-in-time snapshot data.
#[derive(Debug)]
#[non_exhaustive]
pub struct Source {
    id: SourceId,
    name: &'static str,
    schema_version: u16,
    capture: CaptureFn,
    registered: AtomicBool,
    next: AtomicPtr<Self>,
}

/// Callback that contributes one source payload to a snapshot.
pub type CaptureFn = for<'a> fn(SnapshotContext<'a>) -> Result<SourceData, Error>;

impl Source {
    /// Creates a source descriptor suitable for static storage.
    ///
    /// # Panics
    ///
    /// Panics when `name` is empty or `schema_version` is zero.
    #[must_use]
    pub const fn new(id: SourceId, name: &'static str, schema_version: u16, capture: CaptureFn) -> Self {
        assert!(!name.is_empty(), "a seismograph source name must not be empty");
        assert!(schema_version != 0, "a seismograph source schema version must be nonzero");
        Self {
            id,
            name,
            schema_version,
            capture,
            registered: AtomicBool::new(false),
            next: AtomicPtr::new(ptr::null_mut()),
        }
    }
}

/// Recorder data available while a registered source contributes its payload.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct SnapshotContext<'a> {
    events: &'a Events,
}

impl<'a> SnapshotContext<'a> {
    /// Returns the recorder events captured for the complete snapshot.
    #[must_use]
    pub const fn events(self) -> &'a Events {
        self.events
    }
}

/// Registers a process-lifetime snapshot source.
///
/// Repeated registration of the same source is inexpensive and has no effect.
///
/// # Panics
///
/// Panics only if the atomic registry update closure unexpectedly declines an
/// update, which the fixed `Some` result makes unreachable.
pub fn register_source(source: &'static Source) {
    if source.registered.swap(true, Ordering::AcqRel) {
        return;
    }

    SOURCES
        .try_update(Ordering::Release, Ordering::Acquire, |head| {
            source.next.store(head, Ordering::Relaxed);
            Some(ptr::from_ref(source).cast_mut())
        })
        .expect("the source registry update closure always returns Some");
}

/// Owned bytes returned by a snapshot source.
#[non_exhaustive]
pub struct SourceData {
    bytes: SystemBytes,
}

impl SourceData {
    /// Creates zero-filled source storage that bypasses the global allocator.
    ///
    /// # Errors
    ///
    /// Returns an error when the system allocator cannot reserve the storage.
    pub fn zeroed(len: usize) -> Result<Self, Error> {
        SystemBytes::zeroed(len)
            .map(|bytes| Self { bytes })
            .ok_or_else(Error::allocation_failed)
    }

    /// Copies source bytes into storage that bypasses the global allocator.
    ///
    /// # Errors
    ///
    /// Returns an error when the system allocator cannot reserve the storage.
    pub fn copy_from(bytes: &[u8]) -> Result<Self, Error> {
        SystemBytes::copy_from(bytes)
            .map(|bytes| Self { bytes })
            .ok_or_else(Error::allocation_failed)
    }

    fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Returns the source bytes for direct encoding.
    pub fn as_mut_bytes(&mut self) -> &mut [u8] {
        self.bytes.as_mut_slice()
    }
}

impl fmt::Debug for SourceData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceData")
            .field("bytes", &self.bytes.as_slice().len())
            .finish_non_exhaustive()
    }
}

/// One decoded source section.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct SourceSnapshot {
    /// Stable source identity.
    pub id: SourceId,
    /// Human-readable source name.
    pub name: String,
    /// Source-owned payload schema version.
    pub schema_version: u16,
    /// Source-owned encoded payload.
    pub data: Vec<u8>,
}

impl SourceSnapshot {
    /// Creates an empty decoded source section for an identity, name, and schema.
    #[must_use]
    pub fn new(id: SourceId, name: impl Into<String>, schema_version: u16) -> Self {
        Self {
            id,
            name: name.into(),
            schema_version,
            data: Vec::new(),
        }
    }

    /// Sets the source-owned encoded payload.
    #[must_use]
    pub fn data(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.data = data.into();
        self
    }
}

/// A decoded seismograph snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct DecodedSnapshot {
    /// Time spent collecting recorder data and preparing source payloads.
    ///
    /// This partial duration includes recorder collection, source callbacks,
    /// and symbol resolution. It ends before final container sizing, encoding,
    /// destruction of intermediate data, and writing the snapshot file. It
    /// excludes caller-side prewarming before collection starts and is not an
    /// end-to-end capture duration.
    ///
    /// Snapshot files store nanoseconds in a `u64`. Encoding saturates durations
    /// that exceed this range.
    pub capture_duration: Duration,
    /// Retained general-purpose runtime events.
    pub events: Events,
    /// Point-in-time data contributed by registered sources.
    pub sources: Vec<SourceSnapshot>,
    /// Symbols resolved in the producing process for captured event frames.
    ///
    /// Entries have distinct, ascending addresses. Unresolved addresses retain
    /// an entry with missing fields.
    pub symbols: Vec<Symbol>,
}

impl DecodedSnapshot {
    /// Creates an empty snapshot with zero capture duration and an unspecified event clock.
    ///
    /// Set [`Events::clock`] to [`EventClock::CURRENT`] before encoding.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            capture_duration: Duration::ZERO,
            events: Events::new(),
            sources: Vec::new(),
            symbols: Vec::new(),
        }
    }

    /// Sets the capture duration.
    #[must_use]
    pub const fn capture_duration(mut self, capture_duration: Duration) -> Self {
        self.capture_duration = capture_duration;
        self
    }

    /// Sets the retained runtime events.
    #[must_use]
    pub fn events(mut self, events: Events) -> Self {
        self.events = events;
        self
    }

    /// Sets the point-in-time source payloads.
    #[must_use]
    pub fn sources(mut self, sources: Vec<SourceSnapshot>) -> Self {
        self.sources = sources;
        self
    }

    /// Sets the resolved instruction-frame symbols.
    #[must_use]
    pub fn symbols(mut self, symbols: Vec<Symbol>) -> Self {
        self.symbols = symbols;
        self
    }
}

impl Default for DecodedSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// An opaque encoded seismograph snapshot.
#[non_exhaustive]
pub struct Snapshot {
    bytes: Vec<u8>,
}

impl Snapshot {
    /// Returns the complete encoded snapshot.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[cfg(any(test, feature = "monitor"))]
    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// Writes the complete encoded snapshot to a file.
    ///
    /// # Errors
    ///
    /// Returns the filesystem error reported while writing `path`.
    pub fn write_file(&self, path: impl AsRef<Path>) -> Result<(), Error> {
        let _suppression = SuppressionGuard::enter();
        let path = path.as_ref();
        std::fs::write(path, self.as_bytes()).map_err(|source| Error::write_file(path.to_path_buf(), source))
    }
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot").field("bytes", &self.bytes.len()).finish_non_exhaustive()
    }
}

/// Captures general-purpose events and all registered snapshot sources.
///
/// The encoded duration measures collection and source preparation only, not final
/// container sizing/encoding, intermediate-data destruction, or subsequent file I/O.
/// Caller-side prewarming before collection starts is also excluded; source
/// callbacks executed during collection are included.
///
/// # Errors
///
/// Returns an error when a source fails, source identities conflict, or the
/// output buffer cannot be allocated.
pub(crate) fn snapshot(options: SnapshotOptions) -> Result<Snapshot, Error> {
    snapshot_with_recording(options, recorder::try_snapshot)
}

fn snapshot_with_recording(
    options: SnapshotOptions,
    recording: impl FnOnce(EventBufferDisposition) -> Result<Option<Events>, Error>,
) -> Result<Snapshot, Error> {
    let _suppression = SuppressionGuard::enter();
    let started_at = Instant::now();
    let decoded = prepare_snapshot_with(options, recording, || started_at.elapsed(), capture_sources)?;
    encode_snapshot(&decoded)
}

fn prepare_snapshot_with(
    options: SnapshotOptions,
    recording: impl FnOnce(EventBufferDisposition) -> Result<Option<Events>, Error>,
    elapsed: impl FnOnce() -> Duration,
    sources: impl FnOnce(SnapshotContext<'_>) -> Result<Vec<SourceSnapshot>, Error>,
) -> Result<DecodedSnapshot, Error> {
    let events = recording(options.event_buffers)?;
    let mut events = events.unwrap_or_default();
    events.clock = EventClock::CURRENT;
    let sources = sources(SnapshotContext { events: &events })?;
    #[cfg(not(miri))]
    let resolve = symbols::resolve_native;
    #[cfg(miri)]
    let resolve = |_lookup: &mut Symbol| {};
    let mut snapshot = with_symbols(
        DecodedSnapshot {
            events,
            sources,
            ..DecodedSnapshot::default()
        },
        resolve,
    );
    snapshot.capture_duration = elapsed();
    Ok(snapshot)
}

fn with_symbols(mut snapshot: DecodedSnapshot, resolve: impl FnMut(&mut Symbol)) -> DecodedSnapshot {
    snapshot.symbols = symbols::capture(&snapshot.events, resolve);
    snapshot
}

fn encode_snapshot(snapshot: &DecodedSnapshot) -> Result<Snapshot, Error> {
    // Build the private DTO first. This step validates the public model and
    // replaces repeated event stacks with IDs into one shared stack table.
    let wire = wire::from_snapshot(snapshot)?;
    // Size and serialize the Postcard body separately so the final file can
    // contain only the compressed stream after its private envelope.
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The validated wire DTO has no serialization failure path that a deterministic test can induce.")]
    let body_len = postcard::experimental::serialized_size(&wire).map_err(|_error| Error::snapshot_encoding_failed())?;
    let mut body = Vec::new();
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A reserve failure requires process-wide allocator exhaustion and cannot be tested deterministically.")]
    body.try_reserve_exact(body_len).map_err(|_error| Error::allocation_failed())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The pre-sized Vec sink and validated wire DTO have no deterministic serialization failure path.")]
    let body = postcard::to_extend(&wire, body).map_err(|_error| Error::snapshot_encoding_failed())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Both compression backends write to owned vectors and have no deterministic failure path other than allocator exhaustion.")]
    let compressed = compress_body(&body)?;
    // #[gamma::skip(try.propagate_to_unwrap, expr.decrement, expr.increment, reason = "validate_expansion has direct boundary tests; producing a zlib stream at exactly the private ratio boundary would restate compressor-specific output.")]
    validate_expansion(body.len(), compressed.len(), MAX_DECOMPRESSION_RATIO)?;
    // Prefix the compressed body with the private container envelope.
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A Vec length cannot approach usize::MAX closely enough for adding the fixed header to overflow.")]
    // #[gamma::skip(expr.decrement, expr.increment, tag = "non-contractual", reason = "This length only reserves capacity; Vec growth preserves the encoded bytes when the hint differs by one.")]
    let total_len = HEADER_LEN.checked_add(compressed.len()).ok_or_else(Error::allocation_failed)?;
    let mut bytes = Vec::new();
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A reserve failure requires process-wide allocator exhaustion and cannot be tested deterministically.")]
    bytes.try_reserve_exact(total_len).map_err(|_error| Error::allocation_failed())?;
    bytes.extend_from_slice(&MAGIC);
    bytes.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&compressed);
    Ok(Snapshot { bytes })
}

/// Decodes a seismograph snapshot.
///
/// # Errors
///
/// Returns an error when the bytes are malformed or use an unsupported format.
pub fn decode(bytes: &[u8]) -> Result<DecodedSnapshot, Error> {
    // Reject data that does not use the one container version supported by
    // this decoder before allocating decompression or DTO storage.
    // #[gamma::skip(range.exclusive_to_inclusive, expr.increment, tag = "equivalent", reason = "Borrowing one extra byte does not change any inspected header field, and both forms reject inputs too short to contain a body.")]
    let header = bytes.get(..HEADER_LEN).ok_or_else(Error::invalid_format)?;
    if header[..8] != MAGIC
        || u16::from_le_bytes([header[8], header[9]]) != FORMAT_VERSION
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Byte order cannot change whether this reserved two-byte field is zero.")]
        || u16::from_le_bytes([header[10], header[11]]) != 0
    {
        return Err(Error::invalid_format());
    }
    // Expand the zlib stream before Postcard decoding. The decoder's byte
    // count also rejects data appended after the end of the zlib stream.
    let compressed = &bytes[HEADER_LEN..];
    // #[gamma::skip(expr.increment, expr.decrement, reason = "decompress_body has direct exact-boundary tests; reaching a one-byte difference here depends on compressor-specific stream length and would restate the private ratio.")]
    let body = decompress_body(compressed, expansion_limit(compressed.len(), MAX_DECOMPRESSION_RATIO))?;
    // Postcard must consume the complete body. Conversion from the private DTO
    // then validates stack IDs, event payloads, sources, and symbols.
    let (wire, remaining) = postcard::take_from_bytes::<wire::WireSnapshot<'_>>(&body).map_err(|_error| Error::invalid_format())?;
    if !remaining.is_empty() {
        return Err(Error::invalid_format());
    }
    wire::into_snapshot(wire)
}

fn validate_expansion(expanded_bytes: usize, compact_bytes: usize, maximum_ratio: usize) -> Result<(), Error> {
    if expanded_bytes > expansion_limit(compact_bytes, maximum_ratio) {
        return Err(Error::snapshot_encoding_failed());
    }
    Ok(())
}

const fn expansion_limit(compact_bytes: usize, maximum_ratio: usize) -> usize {
    compact_bytes.saturating_mul(maximum_ratio)
}

#[cfg(not(miri))]
fn compress_body(body: &[u8]) -> Result<Vec<u8>, Error> {
    // Level 1 favors snapshot latency while still removing repeated Postcard
    // patterns. Zlib supplies its own stream checksum.
    // #[gamma::skip(literal.int_decrement, literal.int_increment, tag = "non-contractual", reason = "Adjacent compression levels preserve the snapshot format; their latency and size tradeoff requires benchmarks, not a behavior assertion.")]
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::new(1));
    // #[gamma::skip(try.propagate_to_unwrap, reason = "ZlibEncoder<Vec<u8>> cannot report an I/O failure without allocator failure.")]
    encoder.write_all(body).map_err(|_error| Error::snapshot_encoding_failed())?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Finishing a ZlibEncoder<Vec<u8>> has no deterministic error path.")]
    encoder.finish().map_err(|_error| Error::snapshot_encoding_failed())
}

#[cfg(miri)]
fn compress_body(body: &[u8]) -> Result<Vec<u8>, Error> {
    Ok(miniz_oxide::deflate::compress_to_vec_zlib(body, 1))
}

#[cfg(not(miri))]
fn decompress_body(compressed: &[u8], maximum_bytes: usize) -> Result<Vec<u8>, Error> {
    // #[gamma::skip(expr.increment, literal.int_increment, tag = "equivalent", reason = "The body-length check below rejects every byte beyond maximum_bytes regardless of whether the reader buffers one or two extra bytes.")]
    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize converts to u64 on every supported 32-bit and 64-bit target, so the fallback is never observed.")]
    let limit = u64::try_from(maximum_bytes).unwrap_or(u64::MAX).saturating_add(1);
    let mut decoder = ZlibDecoder::new(compressed).take(limit);
    let mut body = Vec::new();
    decoder.read_to_end(&mut body).map_err(|_error| Error::invalid_format())?;
    let decoder = decoder.into_inner();
    if body.len() > maximum_bytes || decoder.total_in() != compressed.len() as u64 {
        return Err(Error::invalid_format());
    }
    Ok(body)
}

#[cfg(any(test, miri))]
fn decompress_body_miniz(mut compressed: &[u8], maximum_bytes: usize) -> Result<Vec<u8>, Error> {
    use miniz_oxide::inflate::stream::{InflateState, inflate};
    use miniz_oxide::{DataFormat, MZFlush, MZStatus};

    let mut state = InflateState::new_boxed(DataFormat::Zlib);
    let mut body = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let result = inflate(&mut state, compressed, &mut chunk, MZFlush::None);
        let status = result.status.map_err(|_error| Error::invalid_format())?;
        if result.bytes_written > maximum_bytes.saturating_sub(body.len()) {
            return Err(Error::invalid_format());
        }
        body.extend_from_slice(&chunk[..result.bytes_written]);
        compressed = &compressed[result.bytes_consumed..];
        if status == MZStatus::StreamEnd {
            return if compressed.is_empty() {
                Ok(body)
            } else {
                Err(Error::invalid_format())
            };
        }
        if status != MZStatus::Ok || (result.bytes_consumed == 0 && result.bytes_written == 0) {
            return Err(Error::invalid_format());
        }
    }
}

fn capture_sources(context: SnapshotContext<'_>) -> Result<Vec<SourceSnapshot>, Error> {
    capture_sources_from(SOURCES.load(Ordering::Acquire), context)
}

fn capture_sources_from(mut source: *mut Source, context: SnapshotContext<'_>) -> Result<Vec<SourceSnapshot>, Error> {
    let mut snapshots = Vec::new();
    while !source.is_null() {
        // SAFETY: registered sources have process lifetime and their next link
        // is initialized before they become visible through SOURCES.
        let descriptor = unsafe { &*source };
        if snapshots.iter().any(|snapshot: &SourceSnapshot| snapshot.id == descriptor.id) {
            return Err(Error::duplicate_source(descriptor.id));
        }
        let data = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (descriptor.capture)(context)))
            .map_err(|_panic| Error::source_failed(descriptor.id, Error::new("seismograph source panicked during snapshot capture")))?
            .map_err(|error| Error::source_failed(descriptor.id, error))?;
        snapshots.push(SourceSnapshot {
            id: descriptor.id,
            name: descriptor.name.to_owned(),
            schema_version: descriptor.schema_version,
            data: data.as_bytes().to_vec(),
        });
        source = descriptor.next.load(Ordering::Acquire);
    }
    Ok(snapshots)
}

struct SystemBytes {
    bytes: SystemSlice<u8>,
}

impl SystemBytes {
    fn zeroed(len: usize) -> Option<Self> {
        SystemSlice::try_zeroed(len).map(|bytes| Self { bytes })
    }

    fn copy_from(bytes: &[u8]) -> Option<Self> {
        Self::copy_from_with(bytes, Self::zeroed)
    }

    fn copy_from_with(bytes: &[u8], allocate: impl FnOnce(usize) -> Option<Self>) -> Option<Self> {
        let mut result = allocate(bytes.len())?;
        result.as_mut_slice().copy_from_slice(bytes);
        Some(result)
    }

    fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

#[cfg(test)]
mod tests;
