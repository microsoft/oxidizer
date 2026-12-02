// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime, worker, and task-location source snapshot model.

use seismograph::recorder::event::{BacktraceCapture, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;

use crate::WorkerRole;

const MAGIC: [u8; 8] = *b"SEISRUNT";
const WIRE_VERSION: u16 = 1;
const SCHEMA_VERSION: u16 = 12;
const HEADER_LEN: usize = 16;
const GLOBAL_TASK_LOCATIONS_LEN: usize = 4;
const RUNTIME_FIXED_LEN: usize = 42;
const WORKER_FIXED_LEN: usize = 22;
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
        version == SCHEMA_VERSION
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

/// Current execution state of a runtime worker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WorkerState {
    /// The worker can execute tasks.
    Running,
    /// The worker is parked.
    Parked,
    /// The worker stopped.
    Stopped,
}

impl WorkerState {
    pub(crate) const fn wire_value(self) -> u8 {
        match self {
            Self::Running => 1,
            Self::Parked => 2,
            Self::Stopped => 3,
        }
    }

    pub(crate) const fn from_wire_value(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Running),
            2 => Some(Self::Parked),
            3 => Some(Self::Stopped),
            _ => None,
        }
    }
}

/// Point-in-time state of one runtime worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Worker {
    /// Process-monotonic worker identity.
    pub id: WorkerId,
    /// Worker function within the runtime.
    pub role: WorkerRole,
    /// Current worker execution state.
    pub state: WorkerState,
    /// Logical processor selected for the worker, when known.
    pub processor_index: Option<u32>,
    /// Seismograph thread recorder associated with the worker, when attached.
    pub thread_id: Option<ThreadId>,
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
    /// Number of workers requested by runtime configuration.
    pub configured_workers: u32,
    /// Backtrace policy used for lifecycle events.
    pub lifecycle_backtraces: BacktraceCapture,
    /// Current logical lifecycle state.
    pub state: RuntimeState,
    /// Runtime creation time.
    pub created_at: EventTimestamp,
    /// Runtime retirement time, when stopped.
    pub retired_at: Option<EventTimestamp>,
    /// Workers registered by this runtime.
    pub workers: Vec<Worker>,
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
    // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "Changing the minimum runtime record size only changes bounded preallocation; the decode loop still reads the wire count and rejects truncated data.")]
    let runtime_capacity = reader.admit_records(runtime_count, RUNTIME_FIXED_LEN)?;
    let mut runtimes = Vec::with_capacity(runtime_capacity);
    for _ in 0..runtime_count {
        runtimes.push(read_runtime(&mut reader)?);
    }
    let task_locations = read_task_locations(&mut reader, task_location_count)?;
    if !reader.remaining().is_empty() {
        return Err(malformed());
    }
    Ok(Snapshot { runtimes, task_locations })
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "boundary-unreachable", reason = "This overflow path requires an in-memory snapshot larger than the platform address space; testing it would require an impossible allocation.")]
pub(crate) fn encoded_len(snapshot: &Snapshot) -> Option<usize> {
    let mut len = HEADER_LEN.checked_add(GLOBAL_TASK_LOCATIONS_LEN)?;
    for runtime in &snapshot.runtimes {
        len = len.checked_add(RUNTIME_FIXED_LEN)?.checked_add(runtime.name.len())?;
        len = len.checked_add(runtime.workers.len().checked_mul(WORKER_FIXED_LEN)?)?;
        for location in &runtime.task_locations {
            len = len.checked_add(TASK_LOCATION_FIXED_LEN)?.checked_add(location.file.len())?;
        }
        u32::try_from(runtime.task_locations.len()).ok()?;
    }
    len = task_locations_len(len, &snapshot.task_locations)?;
    u32::try_from(snapshot.runtimes.len()).ok()?;
    Some(len)
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates the exact output size and all count conversions before encoding, so these writer and conversion errors cannot occur.")]
pub(crate) fn encode(snapshot: &Snapshot, output: &mut [u8]) -> Result<(), ()> {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "If the exact-length precheck is bypassed, Writer still rejects short output and exact output still succeeds with the same bytes.")]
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
    write_task_locations(&mut writer, &snapshot.task_locations)?;
    Ok(())
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates the exact output size and all count conversions before encoding, so these writer and conversion errors cannot occur.")]
fn write_runtime(writer: &mut Writer<'_>, runtime: &Runtime) -> Result<(), ()> {
    writer.u64(runtime.id.get())?;
    writer.u32(u32::try_from(runtime.name.len()).map_err(|_overflow| ())?)?;
    writer.u32(runtime.configured_workers)?;
    writer.u8(backtrace_wire_value(runtime.lifecycle_backtraces))?;
    writer.u8(runtime.state.wire_value())?;
    writer.u64(runtime.created_at.ticks())?;
    writer.u64(runtime.retired_at.map_or(u64::MAX, EventTimestamp::ticks))?;
    writer.u32(u32::try_from(runtime.workers.len()).map_err(|_overflow| ())?)?;
    writer.u32(u32::try_from(runtime.task_locations.len()).map_err(|_overflow| ())?)?;
    writer.write(runtime.name.as_bytes())?;
    for worker in &runtime.workers {
        writer.u64(worker.id.get())?;
        writer.u8(worker.role.wire_value())?;
        writer.u8(worker.state.wire_value())?;
        writer.u32(worker.processor_index.unwrap_or(u32::MAX))?;
        writer.u64(worker.thread_id.map_or(u64::MAX, ThreadId::get))?;
    }
    write_task_locations(writer, &runtime.task_locations)?;
    Ok(())
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates the exact output size and all count conversions before encoding, so these writer and conversion errors cannot occur.")]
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

// #[gamma::skip(try.propagate_to_unwrap, tag = "test-selection", reason = "The exhaustive truncated-prefix test proves this error contract, but duplicating one test per private wire field would only mirror the decoder layout.")]
fn read_runtime(reader: &mut Reader<'_>) -> Result<Runtime, Error> {
    let id = RuntimeId::from_raw(reader.u64()?).ok_or_else(malformed)?;
    let name_len = reader.u32()? as usize;
    let configured_workers = reader.u32()?;
    let lifecycle_backtraces = backtrace_from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let state = RuntimeState::from_wire_value(reader.u8()?).ok_or_else(malformed)?;
    let created_at = EventTimestamp::from_ticks(reader.u64()?);
    let retired_at = optional_timestamp(reader.u64()?);
    let worker_count = reader.u32()? as usize;
    let task_location_count = reader.u32()? as usize;
    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Changing the minimum record size only changes bounded preallocation; the decode loop still reads the wire count and rejects truncated data.")]
    let worker_capacity = reader.admit_records(worker_count, WORKER_FIXED_LEN)?;
    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Changing the minimum record size only changes bounded preallocation; the decode loop still reads the wire count and rejects truncated data.")]
    reader.admit_records(task_location_count, TASK_LOCATION_FIXED_LEN)?;
    let name = std::str::from_utf8(reader.read(name_len)?)
        .map_err(|_invalid_utf8| malformed())?
        .to_owned();
    let mut workers = Vec::with_capacity(worker_capacity);
    for _ in 0..worker_count {
        let id = WorkerId::from_raw(reader.u64()?).ok_or_else(malformed)?;
        let role = WorkerRole::from_wire_value(reader.u8()?).ok_or_else(malformed)?;
        let state = WorkerState::from_wire_value(reader.u8()?).ok_or_else(malformed)?;
        let processor_index = optional_u32(reader.u32()?);
        let thread_id = optional_thread(reader.u64()?);
        workers.push(Worker {
            id,
            role,
            state,
            processor_index,
            thread_id,
        });
    }
    let task_locations = read_task_locations(reader, task_location_count)?;
    Ok(Runtime {
        id,
        name,
        configured_workers,
        lifecycle_backtraces,
        state,
        created_at,
        retired_at,
        workers,
        task_locations,
    })
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "test-selection", reason = "The exhaustive truncated-prefix test proves this error contract, but duplicating one test per private wire field would only mirror the decoder layout.")]
fn read_task_locations(reader: &mut Reader<'_>, count: usize) -> Result<Vec<TaskLocation>, Error> {
    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Changing the minimum record size only changes bounded preallocation; the decode loop still reads the wire count and rejects truncated data.")]
    let capacity = reader.admit_records(count, TASK_LOCATION_FIXED_LEN)?;
    let mut task_locations = Vec::with_capacity(capacity);
    for _ in 0..count {
        let type_descriptor = TypeDescriptorId::from_raw(reader.u64()?).ok_or_else(malformed)?;
        let file_len = reader.u32()? as usize;
        let line = reader.u32()?;
        let column = reader.u32()?;
        let file = std::str::from_utf8(reader.read(file_len)?)
            .map_err(|_invalid_utf8| malformed())?
            .to_owned();
        task_locations.push(TaskLocation {
            type_descriptor,
            file,
            line,
            column,
        });
    }
    Ok(task_locations)
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "boundary-unreachable", reason = "This overflow path requires an in-memory location table larger than the platform address space or u32 record limit.")]
fn task_locations_len(mut len: usize, locations: &[TaskLocation]) -> Option<usize> {
    for location in locations {
        len = len.checked_add(TASK_LOCATION_FIXED_LEN)?.checked_add(location.file.len())?;
    }
    // #[gamma::skip(expr.increment, tag = "boundary-unreachable", reason = "This mutation requires more than u32::MAX in-memory locations, which cannot be constructed for a test.")]
    u32::try_from(locations.len()).ok()?;
    Some(len)
}

const fn optional_u32(value: u32) -> Option<u32> {
    if value == u32::MAX { None } else { Some(value) }
}

fn optional_timestamp(value: u64) -> Option<EventTimestamp> {
    (value != u64::MAX).then(|| EventTimestamp::from_ticks(value))
}

fn optional_thread(value: u64) -> Option<ThreadId> {
    (value != u64::MAX).then(|| ThreadId::new(value))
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

    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returns the exact fixed width before conversion, so the array conversion cannot fail and propagation is equivalent to unwrap.")]
    fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.read(1)?[0])
    }

    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returns the exact fixed width before conversion, so the array conversion cannot fail and propagation is equivalent to unwrap.")]
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.read(2)?.try_into().map_err(|_invalid_length| malformed())?))
    }

    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returns the exact fixed width before conversion, so the array conversion cannot fail and propagation is equivalent to unwrap.")]
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.read(4)?.try_into().map_err(|_invalid_length| malformed())?))
    }

    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "read returns the exact fixed width before conversion, so the array conversion cannot fail and propagation is equivalent to unwrap.")]
    fn u64(&mut self) -> Result<u64, Error> {
        Ok(u64::from_le_bytes(self.read(8)?.try_into().map_err(|_invalid_length| malformed())?))
    }

    // #[gamma::skip(fn_value.ok, parameter.default_shadow, tag = "equivalent", reason = "The return value only preallocates a Vec; the decode loops still use the original wire count and produce the same rows or malformed error.")]
    fn admit_records(&self, count: usize, fixed_len: usize) -> Result<usize, Error> {
        // #[gamma::skip(arith.div_to_mul, tag = "equivalent", reason = "The mutated bound changes only preallocation for admitted data; the decode loop still reads the original count and preserves the result.")]
        let maximum = self.remaining.len() / fixed_len;
        // #[gamma::skip(cond.always_false, reason = "The independently bounded capacity prevents oversized allocation, and the decode loop still rejects a count that exceeds the remaining records.")]
        if count > maximum {
            // #[gamma::skip(result.err_to_ok, reason = "Returning a bounded capacity instead still makes the decode loop reject the truncated payload as malformed.")]
            return Err(malformed());
        }
        // Keep the allocation bounded even when fault injection bypasses the
        // admission branch. The decode loop still uses `count` and reports the
        // truncated payload as malformed.
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "One extra reserved slot changes capacity only; decoded values and errors are unchanged.")]
        // #[gamma::skip(iter.min_to_max, tag = "outofmem", reason = "This mutation removes the independent memory bound but preserves the decode result; asserting its allocation effect would require intentionally risking OOM.")]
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
                configured_workers: 2,
                lifecycle_backtraces: BacktraceCapture::Configured,
                state: RuntimeState::Running,
                created_at: EventTimestamp::from_ticks(3),
                retired_at: None,
                workers: vec![Worker {
                    id: WorkerId::from_raw(4).unwrap(),
                    role: WorkerRole::Core,
                    state: WorkerState::Parked,
                    processor_index: Some(5),
                    thread_id: Some(ThreadId::new(6)),
                }],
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
    fn source_payload_round_trips_multiple_runtimes_with_global_locations() {
        let mut snapshot = fixture();
        let mut second = snapshot.runtimes[0].clone();
        second.id = RuntimeId::from_raw(2).unwrap();
        snapshot.runtimes.push(second);
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];

        encode(&snapshot, &mut bytes).unwrap();

        assert_eq!(decode(&bytes).unwrap(), snapshot);
    }

    #[test]
    fn source_payload_round_trips_all_wire_variants() {
        let mut snapshot = fixture();
        snapshot.runtimes[0].state = RuntimeState::Stopped;
        snapshot.runtimes[0].lifecycle_backtraces = BacktraceCapture::Never;
        snapshot.runtimes[0].retired_at = Some(EventTimestamp::from_ticks(13));
        snapshot.runtimes[0].workers = vec![
            Worker {
                id: WorkerId::from_raw(4).unwrap(),
                role: WorkerRole::Blocking,
                state: WorkerState::Running,
                processor_index: None,
                thread_id: None,
            },
            Worker {
                id: WorkerId::from_raw(5).unwrap(),
                role: WorkerRole::Io,
                state: WorkerState::Stopped,
                processor_index: Some(6),
                thread_id: Some(ThreadId::new(7)),
            },
        ];
        let mut second = snapshot.runtimes[0].clone();
        second.id = RuntimeId::from_raw(2).unwrap();
        second.state = RuntimeState::Stopping;
        second.lifecycle_backtraces = BacktraceCapture::Always;
        snapshot.runtimes.push(second);
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];

        encode(&snapshot, &mut bytes).unwrap();

        assert_eq!(decode(&bytes).unwrap(), snapshot);
    }

    #[test]
    fn malformed_and_unsupported_payloads_are_rejected() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();
        assert_eq!(decode(&bytes[..bytes.len() - 1]).unwrap_err().kind(), ErrorKind::Malformed);
        bytes[8..10].copy_from_slice(&2_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedWireVersion(2));
        bytes[8..10].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        bytes[10..12].copy_from_slice(&9_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedSchemaVersion(9));
    }

    #[test]
    fn every_truncated_prefix_returns_a_malformed_error() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();

        for length in 0..bytes.len() {
            assert_eq!(
                decode(&bytes[..length]).unwrap_err().kind(),
                ErrorKind::Malformed,
                "prefix length {length}"
            );
        }
    }

    #[test]
    fn malformed_wire_values_and_trailing_data_are_rejected() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();

        let cases = [
            (0..1, vec![0]),
            (20..28, 0_u64.to_le_bytes().to_vec()),
            (36..37, vec![0]),
            (37..38, vec![0]),
            (69..77, 0_u64.to_le_bytes().to_vec()),
            (77..78, vec![0]),
            (78..79, vec![0]),
            (91..99, 0_u64.to_le_bytes().to_vec()),
            (62..63, vec![0xff]),
        ];
        for (range, replacement) in cases {
            let mut malformed = bytes.clone();
            malformed[range].copy_from_slice(&replacement);
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
        let mut invalid_location = bytes.clone();
        let location = invalid_location
            .windows(b"src/runtime.rs".len())
            .position(|window| window == b"src/runtime.rs")
            .unwrap();
        invalid_location[location] = 0xff;
        assert_eq!(decode(&invalid_location).unwrap_err().kind(), ErrorKind::Malformed);

        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(decode(&trailing).unwrap_err().kind(), ErrorKind::Malformed);
        let short_len = bytes.len() - 1;
        assert!(encode(&snapshot, &mut bytes[..short_len]).is_err());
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
    fn writer_rejects_output_that_is_too_short() {
        let mut output = [];
        assert!(Writer::new(&mut output).write(&[1]).is_err());
    }

    #[test]
    fn record_counts_are_validated_before_allocation() {
        let snapshot = fixture();
        let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
        encode(&snapshot, &mut bytes).unwrap();
        for range in [12..16, 16..20, 54..58, 58..62] {
            let mut malformed = bytes.clone();
            malformed[range].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(decode(&malformed).unwrap_err().kind(), ErrorKind::Malformed);
        }
    }

    #[test]
    fn empty_and_minimum_payloads_round_trip() {
        let mut minimum = fixture();
        minimum.task_locations.clear();
        minimum.runtimes[0].name.clear();
        minimum.runtimes[0].workers.clear();
        minimum.runtimes[0].task_locations.clear();

        for snapshot in [Snapshot::default(), minimum] {
            let mut bytes = vec![0; encoded_len(&snapshot).unwrap()];
            encode(&snapshot, &mut bytes).unwrap();
            assert_eq!(decode(&bytes).unwrap(), snapshot);
        }
    }
}
