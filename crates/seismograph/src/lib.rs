// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Runtime telemetry for Rust applications.
//!
//! `seismograph` collects allocation, synchronization, I/O, cache, and task events
//! to help investigate memory use, contention, and scheduling. Crates such as
//! `rallocator` and `performables` provide instrumentation.
//!
//! Recording is off by default, with sampling and optional backtraces to control
//! its cost. Events are kept in bounded per-thread buffers. Snapshots combine
//! those events with state supplied by registered sources, such as allocators
//! and runtimes.
//! Each snapshot resolves captured stack addresses inside the application.
//! The file stores available function names and source locations for offline use.
//! This does not require an allocator or runtime source. Missing debug information
//! remains unknown, and events recorded without backtraces cannot gain them later.
//!
//! Producers can attach a source location to an event through
//! [`recorder::event::Record::location`]. Location attachment does not require
//! backtraces or a separate policy flag. Events store attached locations during
//! recording and encode each unique location once in a snapshot.
//!
//! # Usage
//!
//! Enable the event categories you need, run your workload, then capture a
//! snapshot. For ownership and synchronization events:
//!
//! ```rust
//! use seismograph::recorder::event::{EventClass, EventKind, ObjectId, Record};
//! use seismograph::recorder::{Configuration, Policy};
//!
//! let configuration = Configuration::new().general_events(Policy::enabled());
//! seismograph::recorder(configuration);
//!
//! // Run application code that uses instrumented libraries.
//! // To emit an event directly:
//! seismograph::record(EventClass::General, || {
//!     Some(Record::object(EventKind::MutexAccess, ObjectId::new(1)))
//! });
//! let snapshot = seismograph::snapshot(Default::default())?;
//! # let _decoded = seismograph::snapshot::decode(snapshot.as_bytes())?;
//! # seismograph::recorder(Configuration::default());
//! # Ok::<(), seismograph::Error>(())
//! ```
//!
//! Inspect saved snapshots with `seismograph view` from the
//! [Seismograph CLI](https://crates.io/crates/seismograph_cli).
//!
//! # Live monitoring
//!
//! Enable `monitor`, call `seismograph::monitor::Monitor::builder().start()?`, and keep the returned handle alive.
//! Run `seismograph monitor` to connect.
//!
//! # Features
//!
//! - **`monitor`**: Enables the OS-authorized local monitor server.
//! - **`serde`**: Enables configuration serialization and deserialization.
//! - **`test-util`**: Enables `monitor`, the protocol's mock I/O controls,
//!   `monitor::Builder::isolated` for native tests using a temporary registry,
//!   and `recorder::current_thread_events` for thread-local event assertions.
//!   It also provides controlled snapshot construction and symbol resolution.
//!
//! # Configuration files
//!
//! With `serde`, omitted fields use their defaults. Serialized output includes
//! default values. Backtrace capture uses a Boolean. Sampling deterministically
//! selects approximately one in every X distinct object identities, with a
//! denominator from 1 through 1,048,576. Repeated events for one identity get
//! the same sampling decision. Buffer capacity defaults to 65,536 events per
//! participating thread and must be a power of two from 64 through 1,048,576.
//!
//! For example, this JSON records approximately one percent of distinct object identities
//! for general events:
//!
//! ```json
//! {
//!   "general_events": {
//!     "enabled": true,
//!     "capture_backtraces": true,
//!     "event_sampling": 100
//!   }
//! }
//! ```

use std::fmt;
use std::path::PathBuf;

mod location;
pub use location::Location;

/// OS-authorized local monitor server.
#[cfg(any(test, feature = "monitor"))]
#[cfg_attr(docsrs, doc(cfg(feature = "monitor")))]
pub mod monitor;
pub mod recorder;
/// Snapshot types.
pub mod snapshot;
mod system;

/// Opaque error reported by Seismograph operations.
///
/// [`std::error::Error::source`] exposes the underlying cause when available.
#[non_exhaustive]
pub struct Error {
    kind: ErrorKind,
}

enum ErrorKind {
    Message(&'static str),
    SourceFailed {
        source: snapshot::SourceId,
        error: Box<Error>,
    },
    DuplicateSource(snapshot::SourceId),
    InvalidFormat,
    SnapshotEncodingFailed,
    WriteFile {
        path: PathBuf,
        source: std::io::Error,
    },
    #[cfg(any(test, feature = "monitor"))]
    Monitor(monitor::StartupFailure),
}

impl Error {
    /// Creates an error with a static message.
    #[must_use]
    pub const fn new(message: &'static str) -> Self {
        Self {
            kind: ErrorKind::Message(message),
        }
    }

    pub(crate) const fn allocation_failed() -> Self {
        Self::new("seismograph snapshot storage could not be allocated")
    }

    pub(crate) const fn invalid_format() -> Self {
        Self {
            kind: ErrorKind::InvalidFormat,
        }
    }

    pub(crate) const fn snapshot_encoding_failed() -> Self {
        Self {
            kind: ErrorKind::SnapshotEncodingFailed,
        }
    }

    pub(crate) fn source_failed(source: snapshot::SourceId, error: Self) -> Self {
        Self {
            kind: ErrorKind::SourceFailed {
                source,
                error: Box::new(error),
            },
        }
    }

    pub(crate) const fn duplicate_source(source: snapshot::SourceId) -> Self {
        Self {
            kind: ErrorKind::DuplicateSource(source),
        }
    }

    pub(crate) fn write_file(path: PathBuf, source: std::io::Error) -> Self {
        Self {
            kind: ErrorKind::WriteFile { path, source },
        }
    }

    #[cfg(any(test, feature = "monitor"))]
    fn monitor(failure: monitor::StartupFailure) -> Self {
        Self {
            kind: ErrorKind::Monitor(failure),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Error({self})")
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            ErrorKind::Message(message) => f.write_str(message),
            ErrorKind::SourceFailed { source, error } => {
                write!(f, "seismograph source {} failed: {error}", source.get())
            }
            ErrorKind::DuplicateSource(source) => {
                write!(f, "seismograph source {} was registered more than once", source.get())
            }
            ErrorKind::InvalidFormat => f.write_str("the seismograph snapshot is malformed or unsupported"),
            ErrorKind::SnapshotEncodingFailed => f.write_str("the seismograph snapshot could not be encoded"),
            ErrorKind::WriteFile { path, source } => {
                write!(f, "failed to write seismograph snapshot to {}: {source}", path.display())
            }
            #[cfg(any(test, feature = "monitor"))]
            ErrorKind::Monitor(failure) => fmt::Display::fmt(failure, f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.kind {
            ErrorKind::SourceFailed { error, .. } => Some(error),
            ErrorKind::WriteFile { source, .. } => Some(source),
            #[cfg(any(test, feature = "monitor"))]
            ErrorKind::Monitor(failure) => std::error::Error::source(failure),
            _ => None,
        }
    }
}

/// Configures runtime event recording.
pub fn recorder(configuration: recorder::Configuration) {
    recorder::configure(configuration);
}

/// Builds and records an event when its category is enabled.
///
/// `build` runs only when `class` is enabled and this thread is not suppressed.
/// Return `None` from `build` to skip the event. The recorder applies sampling
/// and captures a backtrace according to the category and event policies.
/// Any source location attached through [`recorder::event::Record::location`]
/// is kept on the recorded event.
/// Events from a different category or a concurrent configuration change are dropped.
///
/// # Panics
///
/// Propagates a panic from `build`.
pub fn record(class: recorder::event::EventClass, build: impl FnOnce() -> Option<recorder::event::Record>) {
    let _ = recorder::try_record(class, build);
}

/// Captures runtime events and all registered sources using `options`.
///
/// # Errors
///
/// Returns an error when capture or encoding fails.
pub fn snapshot(options: snapshot::SnapshotOptions) -> Result<snapshot::Snapshot, Error> {
    snapshot::snapshot(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_report_context_and_sources() {
        let allocation = Error::allocation_failed().to_string();
        let format = Error::invalid_format().to_string();
        assert!(!allocation.is_empty());
        assert!(!format.is_empty());
        assert_ne!(allocation, format);
        let source_id = snapshot::SourceId::new(7);
        let cases = [
            (Error::new("custom failure"), "custom failure".to_owned(), false),
            (
                Error::source_failed(source_id, Error::new("source detail")),
                "seismograph source 7 failed: source detail".to_owned(),
                true,
            ),
            (
                Error::duplicate_source(source_id),
                "seismograph source 7 was registered more than once".to_owned(),
                false,
            ),
            (
                Error::snapshot_encoding_failed(),
                "the seismograph snapshot could not be encoded".to_owned(),
                false,
            ),
            (
                Error::write_file(PathBuf::from("snapshot.bin"), std::io::Error::other("disk full")),
                "failed to write seismograph snapshot to snapshot.bin: disk full".to_owned(),
                true,
            ),
        ];

        for (error, expected, has_source) in cases {
            assert_eq!(error.to_string(), expected);
            assert_eq!(format!("{error:?}"), format!("Error({expected})"));
            assert_eq!(std::error::Error::source(&error).is_some(), has_source);
        }

        let nested = Error::source_failed(source_id, Error::new("nested cause"));
        assert_eq!(std::error::Error::source(&nested).unwrap().to_string(), "nested cause");
        let write = Error::write_file(PathBuf::from("snapshot.bin"), std::io::Error::other("write cause"));
        let cause = std::error::Error::source(&write).unwrap().downcast_ref::<std::io::Error>().unwrap();
        assert_eq!(cause.kind(), std::io::ErrorKind::Other);
        assert_eq!(cause.to_string(), "write cause");
    }
}
