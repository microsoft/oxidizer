// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Defines configuration for creating a [`MioContext`](crate::MioContext).
//!
//! See `docs/design.md`, "Driver failures and telemetry".

use observed::Sink;

/// Configuration used to create a [`MioContext`](crate::MioContext).
///
/// [`Default::default`] installs the no-op [`Sink::noop`](https://docs.rs/observed/latest/observed/struct.Sink.html#method.noop).
/// The options implement [`UnwindSafe`](std::panic::UnwindSafe) and
/// [`RefUnwindSafe`](std::panic::RefUnwindSafe).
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
    /// Telemetry destination transferred into shared context state.
    ///
    /// See `docs/design.md`, "Driver failures and telemetry".
    sink: Sink,
}

// The sink moves by ownership and is never mutated through a shared reference,
// so unwinding cannot expose a partially changed option.
impl std::panic::UnwindSafe for MioOptions {}
impl std::panic::RefUnwindSafe for MioOptions {}

impl MioOptions {
    /// Sets the [`Sink`](https://docs.rs/observed/latest/observed/struct.Sink.html) for driver lifecycle and failure events.
    ///
    /// The default is [`Sink::noop`](https://docs.rs/observed/latest/observed/struct.Sink.html#method.noop). Successful
    /// registrations, readiness notifications, polls, and I/O operations do
    /// not emit steady-state events.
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

    /// Transfers the configured sink into new runtime-shared context state.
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
