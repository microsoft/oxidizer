// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use observed::Sink;

/// Options for creating a [`MioContext`](crate::MioContext).
///
/// The default configuration uses a no-op telemetry sink.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MioOptions {
    /// Sink used for driver lifecycle and failure telemetry.
    sink: Sink,
}

// Options expose the telemetry sink only by ownership. No operation mutates a
// sink through a shared reference, so unwinding cannot expose partial options.
impl std::panic::UnwindSafe for MioOptions {}
impl std::panic::RefUnwindSafe for MioOptions {}

impl MioOptions {
    /// Sets the telemetry sink for driver lifecycle and failure events.
    ///
    /// The default is [`Sink::noop`]. Arty Mio does not emit events to this
    /// sink for successful registration, readiness, polling, or I/O
    /// operations.
    #[inline]
    #[must_use]
    pub fn sink(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    pub(crate) fn into_sink(self) -> Sink {
        self.sink
    }
}

impl Default for MioOptions {
    #[inline]
    fn default() -> Self {
        Self { sink: Sink::noop() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_disable_telemetry() {
        assert!(MioOptions::default().sink.is_noop());
    }
}
