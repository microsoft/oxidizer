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

/// Point-in-time state of one logical runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Runtime {
    /// Process-monotonic runtime identity.
    pub id: RuntimeId,
    /// Caller-provided diagnostic name.
    pub name: String,
    /// Backtrace policy used for lifecycle events.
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

/// Runtime source payload decoded from one snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Snapshot {
    /// Active logical runtimes.
    pub runtimes: Vec<Runtime>,
    /// Process-wide spawn locations, including locations from stopped runtimes.
    pub task_locations: Vec<TaskLocation>,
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
        len = len.checked_add(RUNTIME_FIXED_LEN)?.checked_add(runtime.name.len())?;
        len = task_locations_len(len, &runtime.task_locations)?;
    }
    len = task_locations_len(len, &snapshot.task_locations)?;
    u32::try_from(snapshot.runtimes.len()).ok()?;
    u32::try_from(snapshot.task_locations.len()).ok()?;
    Some(len)
}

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

fn write_runtime(writer: &mut Writer<'_>, runtime: &Runtime) -> Result<(), ()> {
    writer.u64(runtime.id.get())?;
    writer.u32(u32::try_from(runtime.name.len()).map_err(|_overflow| ())?)?;
    writer.u8(backtrace_wire_value(runtime.lifecycle_backtraces))?;
    writer.u8(runtime.state.wire_value())?;
    writer.u64(runtime.created_at.ticks())?;
    writer.u64(runtime.retired_at.map_or(u64::MAX, EventTimestamp::ticks))?;
    writer.u32(u32::try_from(runtime.task_locations.len()).map_err(|_overflow| ())?)?;
    writer.write(runtime.name.as_bytes())?;
    write_task_locations(writer, &runtime.task_locations)
}

fn read_runtime(reader: &mut Reader<'_>) -> Result<Runtime, Error> {
    let id = RuntimeId::from_raw(reader.u64()?).ok_or_else(malformed)?;
    let name_len = reader.u32()? as usize;
    let lifecycle_backtraces = backtrace_from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let state = RuntimeState::from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let created_at = EventTimestamp::from_ticks(reader.u64()?);
    let retired_at = optional_timestamp(reader.u64()?);
    let task_location_count = reader.u32()? as usize;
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
    let id = RuntimeId::from_raw(reader.u64()?).ok_or_else(malformed)?;
    let name_len = reader.u32()? as usize;
    let _configured_workers = reader.u32()?;
    let lifecycle_backtraces = backtrace_from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let state = RuntimeState::from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let created_at = EventTimestamp::from_ticks(reader.u64()?);
    let retired_at = optional_timestamp(reader.u64()?);
    let worker_count = reader.u32()? as usize;
    let task_location_count = reader.u32()? as usize;
    reader.admit_records(worker_count, LEGACY_WORKER_FIXED_LEN)?;
    reader.admit_records(task_location_count, TASK_LOCATION_FIXED_LEN)?;
    let name = read_name(reader, name_len)?;
    for _ in 0..worker_count {
        if reader.u64()? == 0 {
            return Err(malformed());
        }
        if !matches!(reader.u8()?, 1..=3) || !matches!(reader.u8()?, 1..=3) {
            return Err(malformed());
        }
        let _processor_index = reader.u32()?;
        let _thread_id = reader.u64()?;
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
    let capacity = reader.admit_records(count, TASK_LOCATION_FIXED_LEN)?;
    let mut task_locations = Vec::with_capacity(capacity);
    for _ in 0..count {
        let type_descriptor = TypeDescriptorId::from_raw(reader.u64()?).ok_or_else(malformed)?;
        let file_len = reader.u32()? as usize;
        let line = reader.u32()?;
        let column = reader.u32()?;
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
        len = len.checked_add(TASK_LOCATION_FIXED_LEN)?.checked_add(location.file.len())?;
    }
    u32::try_from(locations.len()).ok()?;
    Some(len)
}

fn optional_timestamp(value: u64) -> Option<EventTimestamp> {
    (value != u64::MAX).then(|| EventTimestamp::from_ticks(value))
}

const fn backtrace_wire_value(value: BacktraceCapture) -> u8 {
    match value {
        BacktraceCapture::Configured => 1,
        BacktraceCapture::Never => 2,
        BacktraceCapture::Always => 3,
    }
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
        Ok(u16::from_le_bytes(self.read(2)?.try_into().map_err(|_invalid_length| malformed())?))
    }

    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.read(4)?.try_into().map_err(|_invalid_length| malformed())?))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.read(8)?.try_into().map_err(|_invalid_length| malformed())?))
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
        assert_eq!(snapshot.runtimes[0].id, RuntimeId::from_raw(1).unwrap());
        assert!(snapshot.runtimes[0].task_locations.is_empty());
    }
}
