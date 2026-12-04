// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime and task-location source snapshot model.

use seismograph::recorder::event::{BacktraceCapture, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeId, TypeDescriptorId};

const MAGIC: [u8; 8] = *b"SEISRUNT";
const WIRE_VERSION: u16 = 1;
const LEGACY_SCHEMA_VERSION: u16 = 12;
const SCHEMA_VERSION: u16 = 13;
const HEADER_LEN: usize = 20;
const RUNTIME_FIXED_LEN: usize = 34;
const LEGACY_RUNTIME_FIXED_LEN: usize = 42;
const LEGACY_WORKER_FIXED_LEN: usize = 22;
const TASK_LOCATION_FIXED_LEN: usize = 20;

/// Stable identity and schema metadata for the process-wide runtime source.
pub mod source {
    /// Stable source identity spelling `SEISRUNT` in ASCII.
    pub const ID: seismograph::snapshot::SourceId = seismograph::snapshot::SourceId::new(0x5345_4953_5255_4e54);
    /// Human-readable source name.
    pub(crate) const NAME: &str = "runtime";
    /// Current source payload schema version.
    pub const SCHEMA_VERSION: u16 = super::SCHEMA_VERSION;

    /// Returns true when this crate can decode the schema version.
    #[must_use]
    pub const fn supports_schema_version(version: u16) -> bool {
        version == SCHEMA_VERSION || version == super::LEGACY_SCHEMA_VERSION
    }
}

/// Logical lifecycle state of a runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum RuntimeState {
    /// The runtime accepts work.
    Running,
    /// The runtime is stopping.
    Stopping,
    /// The runtime has retired.
    Stopped,
}

impl RuntimeState {
    pub(crate) const fn wire_value(self) -> u8 {
        match self {
            Self::Running => 1,
            Self::Stopping => 2,
            Self::Stopped => 3,
        }
    }

    pub(crate) const fn from_wire_value(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Running),
            2 => Some(Self::Stopping),
            3 => Some(Self::Stopped),
            _ => None,
        }
    }
}

/// Source location associated with one task descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct TaskLocation {
    /// Process-local task descriptor identity.
    pub type_descriptor: TypeDescriptorId,
    /// Source file that spawned the task.
    pub file: String,
    /// One-based source line that spawned the task.
    pub line: u32,
    /// One-based source column that spawned the task.
    pub column: u32,
}

impl TaskLocation {
    /// Creates a source location entry for one task descriptor.
    #[must_use]
    pub fn new(type_descriptor: TypeDescriptorId, file: impl Into<String>, line: u32, column: u32) -> Self {
        Self {
            type_descriptor,
            file: file.into(),
            line,
            column,
        }
    }
}

/// Point-in-time state of one logical runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Runtime {
    /// Process-monotonic runtime identity.
    pub id: RuntimeId,
    /// Caller-provided diagnostic name.
    pub name: String,
    /// Backtrace policy encoded by the source. Current runtime producers use `Configured`.
    pub lifecycle_backtraces: BacktraceCapture,
    /// Current logical lifecycle state.
    pub state: RuntimeState,
    /// Runtime creation time.
    pub created_at: EventTimestamp,
    /// Runtime retirement time, when stopped.
    pub retired_at: Option<EventTimestamp>,
    /// Spawn locations registered by this runtime.
    pub task_locations: Vec<TaskLocation>,
}

impl Runtime {
    /// Creates a running logical runtime snapshot entry with default lifecycle metadata.
    #[must_use]
    pub fn new(id: RuntimeId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            lifecycle_backtraces: BacktraceCapture::Configured,
            state: RuntimeState::Running,
            created_at: EventTimestamp::new(),
            retired_at: None,
            task_locations: Vec::new(),
        }
    }

    /// Sets the encoded lifecycle backtrace policy.
    #[must_use]
    pub const fn lifecycle_backtraces(mut self, lifecycle_backtraces: BacktraceCapture) -> Self {
        self.lifecycle_backtraces = lifecycle_backtraces;
        self
    }

    /// Sets the logical lifecycle state.
    #[must_use]
    pub const fn state(mut self, state: RuntimeState) -> Self {
        self.state = state;
        self
    }

    /// Sets the runtime creation timestamp.
    #[must_use]
    pub const fn created_at(mut self, created_at: EventTimestamp) -> Self {
        self.created_at = created_at;
        self
    }

    /// Sets the runtime retirement timestamp.
    #[must_use]
    pub const fn retired_at(mut self, retired_at: EventTimestamp) -> Self {
        self.retired_at = Some(retired_at);
        self
    }

    /// Sets the spawn locations registered by this runtime.
    #[must_use]
    pub fn task_locations(mut self, task_locations: Vec<TaskLocation>) -> Self {
        self.task_locations = task_locations;
        self
    }
}

/// Runtime source payload decoded from one snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Snapshot {
    /// Active logical runtimes.
    pub runtimes: Vec<Runtime>,
    /// Process-wide spawn locations, including locations from stopped runtimes.
    pub task_locations: Vec<TaskLocation>,
}

impl Snapshot {
    /// Creates an empty runtime source snapshot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            runtimes: Vec::new(),
            task_locations: Vec::new(),
        }
    }

    /// Sets the active logical runtimes.
    #[must_use]
    pub fn runtimes(mut self, runtimes: Vec<Runtime>) -> Self {
        self.runtimes = runtimes;
        self
    }

    /// Sets the process-wide spawn locations.
    #[must_use]
    pub fn task_locations(mut self, task_locations: Vec<TaskLocation>) -> Self {
        self.task_locations = task_locations;
        self
    }
}

/// Error reported while decoding a runtime source payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    kind: ErrorKind,
}

/// Stable category of a runtime source decoding error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The source payload is truncated or internally inconsistent.
    Malformed,
    /// The private wire framing version is unsupported.
    UnsupportedWireVersion(u16),
    /// The runtime telemetry schema version is unsupported.
    UnsupportedSchemaVersion(u16),
}

impl Error {
    const fn new(kind: ErrorKind) -> Self {
        Self { kind }
    }

    /// Returns the stable error category.
    #[must_use]
    pub const fn kind(self) -> ErrorKind {
        self.kind
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            ErrorKind::Malformed => f.write_str("malformed runtime source payload"),
            ErrorKind::UnsupportedWireVersion(version) => write!(f, "unsupported runtime source wire version {version}"),
            ErrorKind::UnsupportedSchemaVersion(version) => write!(f, "unsupported runtime source schema version {version}"),
        }
    }
}

impl std::error::Error for Error {}

/// Decodes one runtime source payload.
///
/// Schema 12 worker records are accepted and ignored. Task events identify
/// logical workers through their recorder thread IDs.
///
/// # Errors
///
/// Returns an error when the payload has an unsupported schema or malformed data.
pub fn decode(bytes: &[u8]) -> Result<Snapshot, Error> {
    let mut reader = Reader::new(bytes);
    if reader.read(MAGIC.len())? != MAGIC {
        return Err(malformed());
    }
    let wire = reader.u16()?;
    if wire != WIRE_VERSION {
        return Err(Error::new(ErrorKind::UnsupportedWireVersion(wire)));
    }
    let schema = reader.u16()?;
    if !source::supports_schema_version(schema) {
        return Err(Error::new(ErrorKind::UnsupportedSchemaVersion(schema)));
    }
    let runtime_count = reader.u32()? as usize;
    let task_location_count = reader.u32()? as usize;
    // #[gamma::skip(cond.always_false, reason = "Each legacy runtime performs its own fixed-length admission and returns the same malformed error if this coarse preflight uses the smaller current record size")]
    let minimum = if schema == LEGACY_SCHEMA_VERSION {
        LEGACY_RUNTIME_FIXED_LEN
    } else {
        RUNTIME_FIXED_LEN
    };
    let runtime_capacity = reader.admit_records(runtime_count, minimum)?;
    let mut runtimes = Vec::with_capacity(runtime_capacity);
    for _ in 0..runtime_count {
        runtimes.push(if schema == LEGACY_SCHEMA_VERSION {
            read_legacy_runtime(&mut reader)?
        } else {
            read_runtime(&mut reader)?
        });
    }
    let task_locations = read_task_locations(&mut reader, task_location_count)?;
    if !reader.remaining().is_empty() {
        return Err(malformed());
    }
    Ok(Snapshot { runtimes, task_locations })
}

pub(crate) fn encoded_len(snapshot: &Snapshot) -> Option<usize> {
    let mut len = HEADER_LEN;
    for runtime in &snapshot.runtimes {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "boundary-unreachable", reason = "Every BacktraceCapture variant constructible in this revision has a wire value; adding a variant requires extending this encoder")]
        backtrace_wire_value(runtime.lifecycle_backtraces)?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "An allocated String cannot exceed u32 length in a simultaneously allocated runtime snapshot on supported targets")]
        u32::try_from(runtime.name.len()).ok()?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The sum of simultaneously allocated runtime names and records cannot exceed the process address space")]
        len = len.checked_add(RUNTIME_FIXED_LEN)?.checked_add(runtime.name.len())?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The sum of simultaneously allocated task locations cannot exceed the process address space")]
        len = task_locations_len(len, &runtime.task_locations)?;
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The sum of simultaneously allocated task locations cannot exceed the process address space")]
    len = task_locations_len(len, &snapshot.task_locations)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A non-zero-sized Runtime vector cannot contain more than u32::MAX entries in the supported address space")]
    u32::try_from(snapshot.runtimes.len()).ok()?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A non-zero-sized TaskLocation vector cannot contain more than u32::MAX entries in the supported address space")]
    u32::try_from(snapshot.task_locations.len()).ok()?;
    Some(len)
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates every writer capacity, count, string length, and wire value before this function writes")]
pub(crate) fn encode(snapshot: &Snapshot, output: &mut [u8]) -> Result<(), ()> {
    if encoded_len(snapshot) != Some(output.len()) {
        return Err(());
    }
    let mut writer = Writer::new(output);
    writer.write(&MAGIC)?;
    writer.u16(WIRE_VERSION)?;
    writer.u16(SCHEMA_VERSION)?;
    writer.u32(u32::try_from(snapshot.runtimes.len()).map_err(|_overflow| ())?)?;
    writer.u32(u32::try_from(snapshot.task_locations.len()).map_err(|_overflow| ())?)?;
    for runtime in &snapshot.runtimes {
        write_runtime(&mut writer, runtime)?;
    }
    write_task_locations(&mut writer, &snapshot.task_locations)
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encode calls this only after encoded_len validates every runtime field and reserves the exact output length")]
fn write_runtime(writer: &mut Writer<'_>, runtime: &Runtime) -> Result<(), ()> {
    writer.u64(runtime.id.get())?;
    writer.u32(u32::try_from(runtime.name.len()).map_err(|_overflow| ())?)?;
    writer.u8(backtrace_wire_value(runtime.lifecycle_backtraces).ok_or(())?)?;
    writer.u8(runtime.state.wire_value())?;
    writer.u64(runtime.created_at.ticks())?;
    writer.u64(runtime.retired_at.map_or(u64::MAX, EventTimestamp::ticks))?;
    writer.u32(u32::try_from(runtime.task_locations.len()).map_err(|_overflow| ())?)?;
    writer.write(runtime.name.as_bytes())?;
    write_task_locations(writer, &runtime.task_locations)
}

fn read_runtime(reader: &mut Reader<'_>) -> Result<Runtime, Error> {
    // #[gamma::skip(expr.decrement,literal.int_decrement, reason = "The outer runtime-count preflight already rejects a one-byte-short fixed record")]
    reader.admit_records(1, RUNTIME_FIXED_LEN)?;
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The fixed runtime-record admission above guarantees these exact-width reads; enum and variable-length validation remain fallible below")]
    let (id, name_len, backtrace, state, created_at, retired_at, task_location_count) = (
        reader.u64()?,
        reader.u32()? as usize,
        reader.u8()?,
        reader.u8()?,
        EventTimestamp::from_ticks(reader.u64()?),
        optional_timestamp(reader.u64()?),
        reader.u32()? as usize,
    );
    let id = RuntimeId::from_raw(id).ok_or_else(malformed)?;
    let lifecycle_backtraces = backtrace_from_wire_value(backtrace).ok_or_else(malformed)?;
    let state = RuntimeState::from_wire_value(state).ok_or_else(malformed)?;
    // #[gamma::skip(expr.decrement, reason = "The task-location decoder performs the exact fixed-length admission and returns the same malformed error")]
    reader.admit_records(task_location_count, TASK_LOCATION_FIXED_LEN)?;
    let name = read_name(reader, name_len)?;
    let task_locations = read_task_locations(reader, task_location_count)?;
    Ok(Runtime {
        id,
        name,
        lifecycle_backtraces,
        state,
        created_at,
        retired_at,
        task_locations,
    })
}

fn read_legacy_runtime(reader: &mut Reader<'_>) -> Result<Runtime, Error> {
    // #[gamma::skip(expr.decrement,literal.int_decrement, reason = "The outer legacy runtime-count preflight already rejects a one-byte-short fixed record")]
    reader.admit_records(1, LEGACY_RUNTIME_FIXED_LEN)?;
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The fixed legacy runtime-record admission above guarantees these exact-width reads; enum and variable-length validation remain fallible below")]
    let (id, name_len, _configured_workers, backtrace, state, created_at, retired_at, worker_count, task_location_count) = (
        reader.u64()?,
        reader.u32()? as usize,
        reader.u32()?,
        reader.u8()?,
        reader.u8()?,
        EventTimestamp::from_ticks(reader.u64()?),
        optional_timestamp(reader.u64()?),
        reader.u32()? as usize,
        reader.u32()? as usize,
    );
    let id = RuntimeId::from_raw(id).ok_or_else(malformed)?;
    let lifecycle_backtraces = backtrace_from_wire_value(backtrace).ok_or_else(malformed)?;
    let state = RuntimeState::from_wire_value(state).ok_or_else(malformed)?;
    // #[gamma::skip(expr.decrement, reason = "Each legacy worker read consumes the exact fixed width and returns the same malformed error")]
    reader.admit_records(worker_count, LEGACY_WORKER_FIXED_LEN)?;
    // #[gamma::skip(expr.decrement, reason = "The task-location decoder performs the exact fixed-length admission and returns the same malformed error")]
    reader.admit_records(task_location_count, TASK_LOCATION_FIXED_LEN)?;
    let name = read_name(reader, name_len)?;
    for _ in 0..worker_count {
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The legacy worker-record admission above guarantees these exact-width reads")]
        let (worker_id, role, worker_state, _processor_index, _thread_id) =
            (reader.u64()?, reader.u8()?, reader.u8()?, reader.u32()?, reader.u64()?);
        if worker_id == 0 {
            return Err(malformed());
        }
        if !matches!(role, 1..=3) || !matches!(worker_state, 1..=3) {
            return Err(malformed());
        }
    }
    let task_locations = read_task_locations(reader, task_location_count)?;
    Ok(Runtime {
        id,
        name,
        lifecycle_backtraces,
        state,
        created_at,
        retired_at,
        task_locations,
    })
}

fn read_name(reader: &mut Reader<'_>, len: usize) -> Result<String, Error> {
    std::str::from_utf8(reader.read(len)?)
        .map(str::to_owned)
        .map_err(|_invalid_utf8| malformed())
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates every task-location field and reserves the exact output length before this function writes")]
fn write_task_locations(writer: &mut Writer<'_>, task_locations: &[TaskLocation]) -> Result<(), ()> {
    for location in task_locations {
        writer.u64(location.type_descriptor.get())?;
        writer.u32(u32::try_from(location.file.len()).map_err(|_overflow| ())?)?;
        writer.u32(location.line)?;
        writer.u32(location.column)?;
        writer.write(location.file.as_bytes())?;
    }
    Ok(())
}

fn read_task_locations(reader: &mut Reader<'_>, count: usize) -> Result<Vec<TaskLocation>, Error> {
    // #[gamma::skip(expr.decrement, reason = "Each task-location record performs the exact fixed-length admission and returns the same malformed error")]
    let capacity = reader.admit_records(count, TASK_LOCATION_FIXED_LEN)?;
    let mut task_locations = Vec::with_capacity(capacity);
    for _ in 0..count {
        // #[gamma::skip(expr.decrement,literal.int_decrement, reason = "The outer task-location count preflight already rejects a one-byte-short fixed record")]
        reader.admit_records(1, TASK_LOCATION_FIXED_LEN)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "The fixed task-location record admission above guarantees these exact-width reads; descriptor and file validation remain fallible below")]
        let (type_descriptor, file_len, line, column) = (reader.u64()?, reader.u32()? as usize, reader.u32()?, reader.u32()?);
        let type_descriptor = TypeDescriptorId::from_raw(type_descriptor).ok_or_else(malformed)?;
        let file = read_name(reader, file_len)?;
        task_locations.push(TaskLocation {
            type_descriptor,
            file,
            line,
            column,
        });
    }
    Ok(task_locations)
}

fn task_locations_len(mut len: usize, locations: &[TaskLocation]) -> Option<usize> {
    for location in locations {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "An allocated String cannot exceed u32 length in a simultaneously allocated task-location vector on supported targets")]
        u32::try_from(location.file.len()).ok()?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The sum of simultaneously allocated task-location files and records cannot exceed the process address space")]
        len = len.checked_add(TASK_LOCATION_FIXED_LEN)?.checked_add(location.file.len())?;
    }
    // #[gamma::skip(try.propagate_to_unwrap,expr.increment, reason = "A non-zero-sized TaskLocation vector cannot exceed u32::MAX entries in the supported address space")]
    u32::try_from(locations.len()).ok()?;
    Some(len)
}

fn optional_timestamp(value: u64) -> Option<EventTimestamp> {
    (value != u64::MAX).then(|| EventTimestamp::from_ticks(value))
}

const fn backtrace_wire_value(value: BacktraceCapture) -> Option<u8> {
    match value {
        BacktraceCapture::Configured => Some(1),
        BacktraceCapture::Never => Some(2),
        BacktraceCapture::Always => Some(3),
        _ => unsupported_backtrace_capture(),
    }
}

#[cfg_attr(coverage_nightly, coverage(off))] // BacktraceCapture is #[non_exhaustive] and every constructible variant is matched above.
const fn unsupported_backtrace_capture() -> Option<u8> {
    None
}

const fn backtrace_from_wire_value(value: u8) -> Option<BacktraceCapture> {
    match value {
        1 => Some(BacktraceCapture::Configured),
        2 => Some(BacktraceCapture::Never),
        3 => Some(BacktraceCapture::Always),
        _ => None,
    }
}

const fn malformed() -> Error {
    Error::new(ErrorKind::Malformed)
}

struct Writer<'a> {
    remaining: &'a mut [u8],
}

impl<'a> Writer<'a> {
    const fn new(output: &'a mut [u8]) -> Self {
        Self { remaining: output }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if self.remaining.len() < bytes.len() {
            return Err(());
        }
        let remaining = std::mem::take(&mut self.remaining);
        let (target, rest) = remaining.split_at_mut(bytes.len());
        target.copy_from_slice(bytes);
        self.remaining = rest;
        Ok(())
    }

    fn u8(&mut self, value: u8) -> Result<(), ()> {
        self.write(&[value])
    }

    fn u16(&mut self, value: u16) -> Result<(), ()> {
        self.write(&value.to_le_bytes())
    }

    fn u32(&mut self, value: u32) -> Result<(), ()> {
        self.write(&value.to_le_bytes())
    }

    fn u64(&mut self, value: u64) -> Result<(), ()> {
        self.write(&value.to_le_bytes())
    }
}

struct Reader<'a> {
    remaining: &'a [u8],
}

impl<'a> Reader<'a> {
    const fn new(input: &'a [u8]) -> Self {
        Self { remaining: input }
    }

    const fn remaining(&self) -> &'a [u8] {
        self.remaining
    }

    fn read(&mut self, len: usize) -> Result<&'a [u8], Error> {
        if self.remaining.len() < len {
            return Err(malformed());
        }
        let (value, remaining) = self.remaining.split_at(len);
        self.remaining = remaining;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.read(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Error> {
        let bytes = self.read(2)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returned the exact requested u16 width, so the slice-to-array conversion cannot fail")]
        Ok(u16::from_le_bytes(bytes.try_into().map_err(|_invalid_length| malformed())?))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        let bytes = self.read(4)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returned the exact requested u32 width, so the slice-to-array conversion cannot fail")]
        Ok(u32::from_le_bytes(bytes.try_into().map_err(|_invalid_length| malformed())?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        let bytes = self.read(8)?;
        // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returned the exact requested u64 width, so the slice-to-array conversion cannot fail")]
        Ok(u64::from_le_bytes(bytes.try_into().map_err(|_invalid_length| malformed())?))
    }

    fn admit_records(&self, count: usize, fixed_len: usize) -> Result<usize, Error> {
        let maximum = self.remaining.len() / fixed_len;
        if count > maximum {
            return Err(malformed());
        }
        Ok(count.min(maximum))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Snapshot {
        Snapshot {
            runtimes: vec![Runtime {
                id: RuntimeId::from_raw(1).unwrap(),
                name: "primary".into(),
                lifecycle_backtraces: BacktraceCapture::Configured,
                state: RuntimeState::Running,
                created_at: EventTimestamp::from_ticks(3),
                retired_at: None,
                task_locations: vec![TaskLocation {
                    type_descriptor: TypeDescriptorId::from_raw(7).unwrap(),
                    file: "src/runtime.rs".into(),
                    line: 8,
                    column: 9,
                }],
            }],
            task_locations: vec![TaskLocation {
                type_descriptor: TypeDescriptorId::from_raw(10).unwrap(),
                file: "src/stopped.rs".into(),
                line: 11,
                column: 12,
            }],
        }
    }

    #[test]
    fn source_payload_round_trips() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();
        assert_eq!(decode(&bytes).unwrap(), snapshot);
    }

    #[test]
    fn source_payload_round_trips_multiple_runtimes_and_wire_variants() {
        let mut snapshot = fixture();
        snapshot.runtimes[0].state = RuntimeState::Stopped;
        snapshot.runtimes[0].lifecycle_backtraces = BacktraceCapture::Never;
        snapshot.runtimes[0].retired_at = Some(EventTimestamp::from_ticks(13));
        let mut second = snapshot.runtimes[0].clone();
        second.id = RuntimeId::from_raw(2).unwrap();
        second.state = RuntimeState::Stopping;
        second.lifecycle_backtraces = BacktraceCapture::Always;
        second.retired_at = None;
        snapshot.runtimes.push(second);
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];

        encode(&snapshot, &mut bytes).unwrap();

        assert_eq!(decode(&bytes).unwrap(), snapshot);
    }

    #[test]
    fn every_truncated_prefix_returns_a_malformed_error() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();

        for length in 0..bytes.len() {
            assert_eq!(decode(&bytes[..length]).unwrap_err().kind(), ErrorKind::Malformed);
        }
    }

    #[test]
    fn unsupported_versions_are_rejected() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();
        bytes[8..10].copy_from_slice(&2_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedWireVersion(2));
        bytes[8..10].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        bytes[10..12].copy_from_slice(&9_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedSchemaVersion(9));
    }

    #[test]
    fn malformed_wire_values_counts_names_and_trailing_data_are_rejected() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();

        for range in [12..16, 16..20, 50..54] {
            let mut malformed = bytes.clone();
            malformed[range].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
        for (offset, replacement) in [(0, 0), (HEADER_LEN, 0), (HEADER_LEN + 12, 0), (HEADER_LEN + 13, 0), (61, 0)] {
            let mut malformed = bytes.clone();
            malformed[offset] = replacement;
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
        let mut invalid_name = bytes.clone();
        let name = invalid_name
            .windows(b"primary".len())
            .position(|window| window == b"primary")
            .unwrap();
        invalid_name[name] = 0xff;
        assert_eq!(decode(&invalid_name).unwrap_err().kind(), ErrorKind::Malformed);
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(decode(&trailing).unwrap_err().kind(), ErrorKind::Malformed);

        let mut short = vec![0xaa; bytes.len() - 1];
        assert!(encode(&snapshot, &mut short).is_err());
        assert!(short.iter().all(|&byte| byte == 0xaa));
        let mut empty = [];
        assert!(Writer::new(&mut empty).write(&[1]).is_err());
    }

    #[test]
    fn variable_lengths_cannot_hide_truncated_following_records() {
        let mut runtimes = fixture();
        runtimes.runtimes[0].task_locations.clear();
        runtimes.task_locations.clear();
        let mut second = runtimes.runtimes[0].clone();
        second.id = RuntimeId::from_raw(2).unwrap();
        runtimes.runtimes.push(second);
        let mut bytes = vec![0; encoded_len(&runtimes).unwrap()];
        encode(&runtimes, &mut bytes).unwrap();
        let original_name_len = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
        for extra in 1..=RUNTIME_FIXED_LEN {
            let mut malformed = bytes.clone();
            malformed[28..32].copy_from_slice(&(original_name_len + u32::try_from(extra).unwrap()).to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }

        let legacy_runtime = || {
            let mut bytes = Vec::new();
            bytes.extend(1_u64.to_le_bytes());
            bytes.extend(0_u32.to_le_bytes());
            bytes.extend(0_u32.to_le_bytes());
            bytes.push(1);
            bytes.push(1);
            bytes.extend(3_u64.to_le_bytes());
            bytes.extend(u64::MAX.to_le_bytes());
            bytes.extend(0_u32.to_le_bytes());
            bytes.extend(0_u32.to_le_bytes());
            bytes
        };
        let mut bytes = MAGIC.to_vec();
        bytes.extend(WIRE_VERSION.to_le_bytes());
        bytes.extend(LEGACY_SCHEMA_VERSION.to_le_bytes());
        bytes.extend(2_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(legacy_runtime());
        bytes.extend(legacy_runtime());
        assert_eq!(decode(&bytes).unwrap().runtimes.len(), 2);
        for extra in 1..=LEGACY_RUNTIME_FIXED_LEN {
            let mut malformed = bytes.clone();
            malformed[28..32].copy_from_slice(&u32::try_from(extra).unwrap().to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }

        let mut bytes = MAGIC.to_vec();
        bytes.extend(WIRE_VERSION.to_le_bytes());
        bytes.extend(LEGACY_SCHEMA_VERSION.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        let mut runtime = legacy_runtime();
        runtime[38..42].copy_from_slice(&1_u32.to_le_bytes());
        bytes.extend(runtime);
        bytes.extend(7_u64.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(8_u32.to_le_bytes());
        bytes.extend(9_u32.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap().runtimes[0].task_locations.len(), 1);
        let mut malformed = bytes;
        malformed[62..70].fill(0);
        assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);

        let mut locations = Snapshot {
            task_locations: fixture().task_locations,
            ..Snapshot::default()
        };
        let mut second = locations.task_locations[0].clone();
        second.type_descriptor = TypeDescriptorId::from_raw(11).unwrap();
        locations.task_locations.push(second);
        let mut bytes = vec![0; encoded_len(&locations).unwrap()];
        encode(&locations, &mut bytes).unwrap();
        let original_file_len = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
        for extra in 1..=TASK_LOCATION_FIXED_LEN {
            let mut malformed = bytes.clone();
            malformed[28..32].copy_from_slice(&(original_file_len + u32::try_from(extra).unwrap()).to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
    }

    #[test]
    fn record_admission_reports_exact_capacity() {
        let reader = Reader::new(&[0; 40]);
        assert_eq!(reader.admit_records(0, 20).unwrap(), 0);
        assert_eq!(reader.admit_records(2, 20).unwrap(), 2);
        assert_eq!(reader.admit_records(3, 20).unwrap_err().kind(), ErrorKind::Malformed);
        assert_eq!(Reader::new(&[]).u8().unwrap_err().kind(), ErrorKind::Malformed);
        assert_eq!(Reader::new(&[]).u16().unwrap_err().kind(), ErrorKind::Malformed);
        assert_eq!(Reader::new(&[]).u32().unwrap_err().kind(), ErrorKind::Malformed);
        assert_eq!(Reader::new(&[]).u64().unwrap_err().kind(), ErrorKind::Malformed);
    }

    #[test]
    fn decode_errors_have_stable_messages_and_sources() {
        for (error, message) in [
            (Error::new(ErrorKind::Malformed), "malformed runtime source payload"),
            (
                Error::new(ErrorKind::UnsupportedWireVersion(7)),
                "unsupported runtime source wire version 7",
            ),
            (
                Error::new(ErrorKind::UnsupportedSchemaVersion(8)),
                "unsupported runtime source schema version 8",
            ),
        ] {
            assert_eq!(error.to_string(), message);
            assert!(std::error::Error::source(&error).is_none());
        }
    }

    #[test]
    fn empty_and_minimum_payloads_round_trip() {
        let mut minimum = fixture();
        minimum.task_locations.clear();
        minimum.runtimes[0].name.clear();
        minimum.runtimes[0].task_locations.clear();

        for snapshot in [Snapshot::default(), minimum] {
            let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
            encode(&snapshot, &mut bytes).unwrap();
            assert_eq!(decode(&bytes).unwrap(), snapshot);
        }

        let location = Snapshot {
            runtimes: Vec::new(),
            task_locations: vec![TaskLocation {
                type_descriptor: TypeDescriptorId::from_raw(1).unwrap(),
                file: String::new(),
                line: 0,
                column: 0,
            }],
        };
        let mut bytes = vec![0; encoded_len(&location).unwrap()];
        encode(&location, &mut bytes).unwrap();
        assert_eq!(decode(&bytes).unwrap(), location);

        let local_location = Snapshot {
            runtimes: vec![Runtime {
                id: RuntimeId::from_raw(1).unwrap(),
                name: String::new(),
                lifecycle_backtraces: BacktraceCapture::Configured,
                state: RuntimeState::Running,
                created_at: EventTimestamp::from_ticks(1),
                retired_at: None,
                task_locations: vec![TaskLocation {
                    type_descriptor: TypeDescriptorId::from_raw(2).unwrap(),
                    file: String::new(),
                    line: 0,
                    column: 0,
                }],
            }],
            task_locations: Vec::new(),
        };
        let mut bytes = vec![0; encoded_len(&local_location).unwrap()];
        encode(&local_location, &mut bytes).unwrap();
        assert_eq!(decode(&bytes).unwrap(), local_location);
    }

    #[test]
    fn legacy_worker_records_are_accepted_and_ignored() {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(WIRE_VERSION.to_le_bytes());
        bytes.extend(LEGACY_SCHEMA_VERSION.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(1_u64.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.push(1);
        bytes.push(1);
        bytes.extend(3_u64.to_le_bytes());
        bytes.extend(u64::MAX.to_le_bytes());
        bytes.extend(1_u32.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes());
        bytes.extend(2_u64.to_le_bytes());
        bytes.push(1);
        bytes.push(1);
        bytes.extend(u32::MAX.to_le_bytes());
        bytes.extend(4_u64.to_le_bytes());

        let snapshot = decode(&bytes).unwrap();

        assert_eq!(snapshot.runtimes.len(), 1);
        assert_eq!(
            (
                snapshot.runtimes[0].id,
                snapshot.runtimes[0].name.as_str(),
                snapshot.runtimes[0].lifecycle_backtraces,
                snapshot.runtimes[0].state,
                snapshot.runtimes[0].created_at,
                snapshot.runtimes[0].retired_at,
                snapshot.runtimes[0].task_locations.len(),
            ),
            (
                RuntimeId::from_raw(1).unwrap(),
                "",
                BacktraceCapture::Configured,
                RuntimeState::Running,
                EventTimestamp::from_ticks(3),
                None,
                0,
            )
        );

        for offset in [20, 36, 37, 54, 62, 70, 71] {
            let mut malformed = bytes.clone();
            malformed[offset] = 0;
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
        for range in [54..58, 58..62] {
            let mut malformed = bytes.clone();
            malformed[range].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
        let mut retired = bytes;
        retired[46..54].copy_from_slice(&5_u64.to_le_bytes());
        assert_eq!(
            decode(&retired).unwrap().runtimes[0].retired_at,
            Some(EventTimestamp::from_ticks(5))
        );
    }
}
