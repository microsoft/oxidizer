// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A lightweight, clonable wrapper around [`Backtrace`].

use std::backtrace::{Backtrace as StdBacktrace, BacktraceStatus};
use std::fmt;
use std::sync::Arc;

/// A lightweight, clonable wrapper around [`Backtrace`].
///
/// This type provides cloning support for backtraces while minimizing overhead:
/// - Captured backtraces are stored in an [`Arc`] for efficient sharing
/// - Disabled and unsupported backtraces require no heap allocation
#[derive(Debug, Clone)]
pub(crate) enum Backtrace {
    /// A captured backtrace
    Captured(Arc<StdBacktrace>),
    /// A disabled backtrace
    Disabled,
    /// An unsupported backtrace
    Unsupported,
}

impl Backtrace {
    /// Create a `Backtrace` from a standard backtrace.
    #[cfg_attr(coverage_nightly, coverage(off))] // we can't create Unsupported backtraces in tests
    pub(crate) fn from_backtrace(bt: StdBacktrace) -> Self {
        Self::from_status(&bt.status(), || Arc::new(bt))
    }

    fn from_status(status: &BacktraceStatus, captured: impl FnOnce() -> Arc<StdBacktrace>) -> Self {
        match status {
            BacktraceStatus::Disabled => Self::Disabled,
            BacktraceStatus::Unsupported => Self::Unsupported,
            _ => Self::Captured(captured()),
        }
    }

    /// Capture a new backtrace.
    pub(crate) fn capture() -> Self {
        let bt = StdBacktrace::capture();
        Self::from_backtrace(bt)
    }

    /// Create a disabled backtrace.
    pub(crate) fn disabled() -> Self {
        Self::Disabled
    }

    /// Get the status of the backtrace.
    pub(crate) fn status(&self) -> BacktraceStatus {
        match self {
            Self::Captured(bt) => bt.status(),
            Self::Disabled => BacktraceStatus::Disabled,
            Self::Unsupported => BacktraceStatus::Unsupported,
        }
    }

    /// Get a reference to the inner backtrace, if captured.
    pub(crate) fn as_backtrace(&self) -> &StdBacktrace {
        static DISABLED_BACKTRACE: StdBacktrace = StdBacktrace::disabled();
        match self {
            Self::Captured(bt) => bt.as_ref(),
            _ => &DISABLED_BACKTRACE,
        }
    }
}

/// Writes the captured-backtrace heading and payload only when capture succeeded.
pub(crate) fn write_captured_backtrace<W: fmt::Write>(
    output: &mut W,
    status: &BacktraceStatus,
    payload: &(impl fmt::Display + ?Sized),
) -> fmt::Result {
    if *status != BacktraceStatus::Captured {
        return Ok(());
    }

    output.write_str("\n\nBacktrace:\n")?;
    write!(output, "{payload}")
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn captured_backtrace_writes_heading_before_forwarding_payload() {
        struct SyntheticPayload<'a>(&'a Cell<bool>);

        impl fmt::Display for SyntheticPayload<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.set(true);
                f.write_str("payload")
            }
        }

        let forwarded = Cell::new(false);
        let mut output = String::new();
        write_captured_backtrace(&mut output, &BacktraceStatus::Captured, &SyntheticPayload(&forwarded)).unwrap();

        assert!(forwarded.get());
        assert_eq!(output, "\n\nBacktrace:\npayload");
    }

    #[test]
    fn unavailable_backtraces_omit_heading_and_payload() {
        for status in [BacktraceStatus::Disabled, BacktraceStatus::Unsupported] {
            let mut output = String::new();
            write_captured_backtrace(&mut output, &status, &UnformattedPayload).unwrap();
            assert!(output.is_empty());
        }
    }

    #[test]
    fn captured_backtrace_propagates_sink_failures() {
        struct FailingSink;

        impl fmt::Write for FailingSink {
            fn write_str(&mut self, _: &str) -> fmt::Result {
                Err(fmt::Error)
            }
        }

        let result = write_captured_backtrace(&mut FailingSink, &BacktraceStatus::Captured, &"payload");
        assert_eq!(result, Err(fmt::Error));
    }

    #[test]
    fn status_conversion_keeps_unsupported_distinct_and_captures_only_on_demand() {
        for (status, unsupported) in [(BacktraceStatus::Disabled, false), (BacktraceStatus::Unsupported, true)] {
            let converted = Backtrace::from_status(&status, || panic!("this status must not allocate a captured backtrace"));
            assert_eq!(matches!(converted, Backtrace::Unsupported), unsupported);
            assert_eq!(matches!(converted, Backtrace::Disabled), !unsupported);
        }
        let captured = Arc::new(StdBacktrace::disabled());
        let converted = Backtrace::from_status(&BacktraceStatus::Captured, || Arc::clone(&captured));
        let Backtrace::Captured(actual) = converted else {
            panic!("captured status must preserve the backtrace");
        };
        assert!(Arc::ptr_eq(&actual, &captured));
    }

    #[test]
    fn cloning() {
        let bt1 = Backtrace::capture();
        let bt2 = bt1.clone();
        assert_eq!(bt1.status(), bt2.status());
    }

    #[test]
    fn from_std_backtrace() {
        let std_bt = StdBacktrace::capture();
        let status = std_bt.status();
        let bt = Backtrace::from_backtrace(std_bt);
        assert_eq!(bt.status(), status);

        let disabled_bt = StdBacktrace::disabled();
        let bt_disabled = Backtrace::from_backtrace(disabled_bt);
        assert_eq!(bt_disabled.status(), BacktraceStatus::Disabled);
        assert!(matches!(bt_disabled, Backtrace::Disabled));
    }

    #[test]
    fn status_conversion() {
        let bt = Backtrace::Captured(Arc::new(StdBacktrace::disabled()));
        assert_eq!(bt.status(), BacktraceStatus::Disabled);
        let bt = Backtrace::Disabled;
        assert_eq!(bt.status(), BacktraceStatus::Disabled);

        let bt = Backtrace::Unsupported;
        assert_eq!(bt.status(), BacktraceStatus::Unsupported);
    }

    /// Ensures unavailable statuses do not invoke the supplied display payload.
    struct UnformattedPayload;

    impl fmt::Display for UnformattedPayload {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            panic!("unavailable backtraces must not format a payload")
        }
    }
}
