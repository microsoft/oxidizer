// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]

//! Runtime insights for Rust applications.
//!
//! `seismograph` collects allocation, synchronization, I/O, cache, and task events
//! to help investigate memory use, contention, and scheduling. Crates such as
//! [`arty`](https://docs.rs/arty), [`performables`](https://docs.rs/performables),
//! and [`rallocator`](https://docs.rs/rallocator) provide instrumentation.
//!
//! # Recording
//!
//! The preferred way to use Seismograph is through [`arty`](https://docs.rs/arty),
//! which has built-in support. The example below is for manual recording and
//! snapshot capture:
//!
//! ```rust
//! use seismograph::recorder::{Configuration, Policy};
//!
//! seismograph::recorder(Configuration::new().general_events(Policy::enabled()));
//! // Run application code that uses instrumented crates.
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
//! Enable the `monitor` feature, start the local monitor, and keep the handle alive:
//!
//! ```rust,no_run
//! # fn main() {
//! # #[cfg(feature = "monitor")] {
//! # (|| {
//! let monitor = seismograph::monitor::Monitor::builder().start()?;
//! # drop(monitor);
//! # Ok::<(), seismograph::Error>(())
//! # })().unwrap();
//! # }
//! # }
//! ```
//!
//! Run `seismograph monitor` from the [Seismograph CLI](https://crates.io/crates/seismograph_cli) to connect.
//!
//! <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/seismograph/docs/images/seismograph-monitor.png" alt="Seismograph live monitor connected to an Arty runtime, showing live event rates, connection info, and worker thread activity" />
//!
//! # Features
//!
//! - **`monitor`**: Enables the OS-authorized local monitor server.
//! - **`serde`**: Enables configuration serialization and deserialization.
//! - **`test-util`**: Enables `monitor`, the protocol's mock I/O controls,
//!   `monitor::Builder::isolated` for native tests using a temporary registry,
//!   `recorder::current_thread_events` for assertions on events retained by the
//!   calling thread. Use snapshots for multi-thread assertions. The feature
//!   also provides controlled snapshot construction and symbol resolution.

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
        let allocation = Error::allocation_failed();
        let format = Error::invalid_format();
        assert!(matches!(&allocation.kind, ErrorKind::Message(_)));
        assert!(matches!(&format.kind, ErrorKind::InvalidFormat));
        assert_renderable(&allocation);
        assert_renderable(&format);
        // Intentional implementation-detail checks: verify important causes are not silently dropped.
        assert!(std::error::Error::source(&allocation).is_none());
        assert!(std::error::Error::source(&format).is_none());

        let source_id = snapshot::SourceId::new(7);
        let custom = Error::new("custom failure");
        assert!(matches!(&custom.kind, ErrorKind::Message(_)));
        assert!(custom.to_string().contains("custom failure"));
        assert_renderable(&custom);
        assert!(std::error::Error::source(&custom).is_none());

        let nested = Error::source_failed(source_id, Error::new("nested cause"));
        assert!(matches!(
            &nested.kind,
            ErrorKind::SourceFailed { source, .. } if *source == source_id
        ));
        assert!(nested.to_string().contains("nested cause"));
        assert_renderable(&nested);
        assert_source_text(&nested, "nested cause");

        let duplicate = Error::duplicate_source(source_id);
        assert!(matches!(&duplicate.kind, ErrorKind::DuplicateSource(source) if *source == source_id));
        assert_renderable(&duplicate);

        let encoding = Error::snapshot_encoding_failed();
        assert!(matches!(&encoding.kind, ErrorKind::SnapshotEncodingFailed));
        assert_renderable(&encoding);

        let write = Error::write_file(PathBuf::from("snapshot.bin"), std::io::Error::other("write cause"));
        assert!(matches!(
            &write.kind,
            ErrorKind::WriteFile { path, source }
                if path == &PathBuf::from("snapshot.bin") && source.kind() == std::io::ErrorKind::Other
        ));
        assert!(write.to_string().contains("write cause"));
        assert_renderable(&write);
        assert!(source_chain(&write).any(|source| {
            source
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::Other)
        }));

        let monitor = Error::monitor(monitor::StartupFailure::Bind(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "monitor cause",
        )));
        assert!(source_chain(&monitor).any(|source| {
            source
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
        }));
        let invalid_identity = Error::monitor(monitor::StartupFailure::InvalidIdentity);
        assert!(std::error::Error::source(&invalid_identity).is_none());
    }

    fn assert_source_text(error: &Error, expected: &str) {
        assert!(source_chain(error).any(|source| source.to_string().contains(expected)));
    }

    fn source_chain<'a>(error: &'a Error) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> + 'a {
        std::iter::successors(std::error::Error::source(error), |source| std::error::Error::source(*source))
    }

    /// Verifies the public error renders without constraining its wording or layout.
    fn assert_renderable(error: &Error) {
        assert!(!error.to_string().is_empty());
        assert!(!format!("{error:?}").is_empty());
    }
}
