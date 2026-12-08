// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime source snapshot model.

use std::borrow::Cow;

use seismograph::recorder::event::{BacktraceCapture, EventTimestamp};
use seismograph::recorder::runtime::RuntimeId;
use serde::{Deserialize, Serialize};

const MAGIC: [u8; 8] = *b"SEISRUNT";
const WIRE_VERSION: u16 = 2;
const SCHEMA_VERSION: u16 = 14;
const HEADER_LEN: usize = 12;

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
}

/// Runtime source payload decoded from one snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Snapshot {
    /// Active logical runtimes.
    pub runtimes: Vec<Runtime>,
}

impl Snapshot {
    /// Creates an empty runtime source snapshot.
    #[must_use]
    pub const fn new() -> Self {
        Self { runtimes: Vec::new() }
    }

    /// Sets the active logical runtimes.
    #[must_use]
    pub fn runtimes(mut self, runtimes: Vec<Runtime>) -> Self {
        self.runtimes = runtimes;
        self
    }
}

/// Error reported while encoding or decoding a runtime source payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    kind: ErrorKind,
}

/// Stable category of a runtime source codec error.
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

#[derive(Deserialize, Serialize)]
struct WireSnapshot<'a> {
    #[serde(borrow)]
    runtimes: Vec<WireRuntime<'a>>,
}

#[derive(Deserialize, Serialize)]
struct WireRuntime<'a> {
    id: u64,
    #[serde(borrow)]
    name: Cow<'a, str>,
    lifecycle_backtraces: u8,
    state: u8,
    created_at: u64,
    retired_at: Option<u64>,
}

impl<'a> WireSnapshot<'a> {
    fn from_snapshot(snapshot: &'a Snapshot) -> Option<Self> {
        let mut runtimes = Vec::with_capacity(snapshot.runtimes.len());
        for runtime in &snapshot.runtimes {
            // #[gamma::skip(try.propagate_to_unwrap, tag = "boundary-unreachable", reason = "Every BacktraceCapture variant constructible in this revision has a wire value; adding a variant requires extending this encoder")]
            let lifecycle_backtraces = backtrace_wire_value(runtime.lifecycle_backtraces)?;
            runtimes.push(WireRuntime {
                id: runtime.id.get(),
                name: Cow::Borrowed(runtime.name.as_str()),
                lifecycle_backtraces,
                state: runtime.state.wire_value(),
                created_at: runtime.created_at.ticks(),
                retired_at: runtime.retired_at.map(EventTimestamp::ticks),
            });
        }
        Some(Self { runtimes })
    }

    fn into_snapshot(self) -> Result<Snapshot, Error> {
        let mut runtimes = Vec::with_capacity(self.runtimes.len());
        for runtime in self.runtimes {
            let id = RuntimeId::from_raw(runtime.id).ok_or_else(malformed)?;
            let lifecycle_backtraces = backtrace_from_wire_value(runtime.lifecycle_backtraces).ok_or_else(malformed)?;
            let state = RuntimeState::from_wire_value(runtime.state).ok_or_else(malformed)?;
            runtimes.push(Runtime {
                id,
                name: runtime.name.into_owned(),
                lifecycle_backtraces,
                state,
                created_at: EventTimestamp::from_ticks(runtime.created_at),
                retired_at: runtime.retired_at.map(EventTimestamp::from_ticks),
            });
        }
        Ok(Snapshot { runtimes })
    }
}

/// Decodes one runtime source payload.
///
/// # Errors
///
/// Returns an error when the payload has an unsupported schema or malformed data.
pub fn decode(bytes: &[u8]) -> Result<Snapshot, Error> {
    // #[gamma::skip(range.exclusive_to_inclusive, expr.increment, tag = "equivalent", reason = "Borrowing one extra byte does not change any inspected header field, and both forms reject inputs too short to contain a Postcard body.")]
    let header = bytes.get(..HEADER_LEN).ok_or_else(malformed)?;
    if header[..MAGIC.len()] != MAGIC {
        return Err(malformed());
    }
    let wire = u16::from_le_bytes([header[8], header[9]]);
    if wire != WIRE_VERSION {
        return Err(Error::new(ErrorKind::UnsupportedWireVersion(wire)));
    }
    let schema = u16::from_le_bytes([header[10], header[11]]);
    if !source::supports_schema_version(schema) {
        return Err(Error::new(ErrorKind::UnsupportedSchemaVersion(schema)));
    }
    let (wire, remaining) = postcard::take_from_bytes::<WireSnapshot<'_>>(&bytes[HEADER_LEN..]).map_err(|_error| malformed())?;
    if !remaining.is_empty() {
        return Err(malformed());
    }
    wire.into_snapshot()
}

/// Encodes one runtime source payload.
///
/// # Errors
///
/// Returns an error when the snapshot contains an unsupported field value or
/// cannot be serialized.
pub fn encode(snapshot: &Snapshot) -> Result<Vec<u8>, Error> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every BacktraceCapture variant constructible in this revision has a wire value and in-memory snapshots cannot overflow usize")]
    let len = encoded_len(snapshot).ok_or_else(malformed)?;
    let mut bytes = vec![0; len];
    // #[gamma::skip(try.propagate_to_unwrap, reason = "encoded_len validated every field and computed the exact buffer length")]
    encode_into(snapshot, &mut bytes).map_err(|()| malformed())?;
    Ok(bytes)
}

pub(crate) fn encoded_len(snapshot: &Snapshot) -> Option<usize> {
    // #[gamma::skip(try.propagate_to_unwrap, tag = "boundary-unreachable", reason = "Every BacktraceCapture variant constructible in this revision converts to a WireSnapshot")]
    let wire = WireSnapshot::from_snapshot(snapshot)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The validated wire DTO has no deterministic serialization failure path")]
    let body_len = postcard::experimental::serialized_size(&wire).ok()?;
    HEADER_LEN.checked_add(body_len)
}

// #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "encoded_len validates every runtime field and exact output length before this function writes")]
pub(crate) fn encode_into(snapshot: &Snapshot, output: &mut [u8]) -> Result<(), ()> {
    let wire = WireSnapshot::from_snapshot(snapshot).ok_or(())?;
    let body_len = postcard::experimental::serialized_size(&wire).map_err(|_error| ())?;
    if HEADER_LEN.checked_add(body_len) != Some(output.len()) {
        return Err(());
    }
    output[..MAGIC.len()].copy_from_slice(&MAGIC);
    output[8..10].copy_from_slice(&WIRE_VERSION.to_le_bytes());
    output[10..12].copy_from_slice(&SCHEMA_VERSION.to_le_bytes());
    let written = postcard::to_slice(&wire, &mut output[HEADER_LEN..]).map_err(|_error| ())?;
    debug_assert_eq!(written.len(), body_len);
    Ok(())
}

fn backtrace_wire_value(value: BacktraceCapture) -> Option<u8> {
    const WIRE_VALUES: [(BacktraceCapture, u8); 3] = [
        (BacktraceCapture::Configured, 1),
        (BacktraceCapture::Never, 2),
        (BacktraceCapture::Always, 3),
    ];
    WIRE_VALUES
        .into_iter()
        .find_map(|(capture, wire)| (capture == value).then_some(wire))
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
            }],
        }
    }

    fn encode_wire(wire: &WireSnapshot<'_>) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        bytes.extend_from_slice(&SCHEMA_VERSION.to_le_bytes());
        bytes.extend_from_slice(&postcard::to_stdvec(wire).unwrap());
        bytes
    }

    #[test]
    fn source_payload_round_trips() {
        let snapshot = fixture();
        let bytes = encode(&snapshot).unwrap();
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

        let bytes = encode(&snapshot).unwrap();

        assert_eq!(decode(&bytes).unwrap(), snapshot);
    }

    #[test]
    fn every_truncated_prefix_returns_a_malformed_error() {
        let snapshot = fixture();
        let bytes = encode(&snapshot).unwrap();

        for length in 0..bytes.len() {
            assert_eq!(decode(&bytes[..length]).unwrap_err().kind(), ErrorKind::Malformed);
        }
    }

    #[test]
    fn unsupported_versions_are_rejected() {
        let snapshot = fixture();
        let mut bytes = encode(&snapshot).unwrap();
        bytes[8..10].copy_from_slice(&1_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedWireVersion(1));
        bytes[8..10].copy_from_slice(&WIRE_VERSION.to_le_bytes());
        bytes[10..12].copy_from_slice(&13_u16.to_le_bytes());
        assert_eq!(decode(&bytes).unwrap_err().kind(), ErrorKind::UnsupportedSchemaVersion(13));
    }

    #[test]
    fn malformed_wire_values_names_and_trailing_data_are_rejected() {
        let snapshot = fixture();
        let bytes = encode(&snapshot).unwrap();

        let mut bad_magic = bytes.clone();
        bad_magic[0] = 0;
        assert_eq!(decode(&bad_magic).unwrap_err().kind(), ErrorKind::Malformed);

        let valid_runtime = WireRuntime {
            id: 1,
            name: Cow::Borrowed("primary"),
            lifecycle_backtraces: 1,
            state: 1,
            created_at: 3,
            retired_at: None,
        };
        for invalid in [
            WireRuntime { id: 0, ..valid_runtime },
            WireRuntime {
                lifecycle_backtraces: 0,
                ..WireRuntime {
                    id: 1,
                    name: Cow::Borrowed("primary"),
                    lifecycle_backtraces: 1,
                    state: 1,
                    created_at: 3,
                    retired_at: None,
                }
            },
            WireRuntime {
                state: 0,
                ..WireRuntime {
                    id: 1,
                    name: Cow::Borrowed("primary"),
                    lifecycle_backtraces: 1,
                    state: 1,
                    created_at: 3,
                    retired_at: None,
                }
            },
        ] {
            let malformed = encode_wire(&WireSnapshot { runtimes: vec![invalid] });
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
        assert!(encode_into(&snapshot, &mut short).is_err());
        assert!(short.iter().all(|&byte| byte == 0xaa));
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
        minimum.runtimes[0].name.clear();

        for snapshot in [Snapshot::default(), minimum] {
            let bytes = encode(&snapshot).unwrap();
            assert_eq!(decode(&bytes).unwrap(), snapshot);
        }
    }
}
