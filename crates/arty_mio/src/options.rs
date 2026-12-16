// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Defines context configuration.

use observed::Sink;

/// Configures creation of a [`MioContext`](crate::MioContext).
///
/// The default options use a no-op telemetry
/// [`Sink`](https://docs.rs/observed/latest/observed/struct.Sink.html).
///
/// # Examples
///
/// ```
/// use arty_mio::MioOptions;
/// use observed::Sink;
///
/// let options = MioOptions::default().sink(Sink::noop());
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MioOptions {
    /// Receives driver lifecycle and failure events.
    sink: Sink,
}

// The sink moves by ownership and is never mutated through a shared reference,
// so unwinding cannot expose a partially changed option.
impl std::panic::UnwindSafe for MioOptions {}
impl std::panic::RefUnwindSafe for MioOptions {}

impl MioOptions {
    /// Sets the [`Sink`](https://docs.rs/observed/latest/observed/struct.Sink.html) for driver lifecycle and failure events.
    ///
    /// The default sink discards events. Successful registration, readiness,
    /// polling, and I/O operations emit no events.
    ///
    /// # Examples
    ///
    /// ```
    /// use arty_mio::MioOptions;
    /// use observed::Sink;
    ///
    /// let options = MioOptions::default().sink(Sink::noop());
    /// ```
    #[inline]
    #[must_use]
    pub fn sink(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    /// Transfers the configured sink into the shared context state.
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
