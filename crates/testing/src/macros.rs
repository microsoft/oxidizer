// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// We assert unwind safety here because the topic is too much hassle to worry about and since
// #[should_panic] does not require us to worry about it, we are not going to worry about it here.
#[macro_export]
macro_rules! assert_panic {
    ($stmt:stmt$(,)?) => {
        #[allow(clippy::multi_assignments, reason = "macro untidiness")]
        #[expect(clippy::allow_attributes, reason = "macro untidiness")]
        ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| -> () { _ = { $stmt } }))
            .expect_err("assert_panic! argument did not panic")
    };
}

/// Checks a base `Display` message and recognized continuations.
///
/// The continuation may contain a backtrace, a cause, or an enrichment entry.
/// The macro panics for any other continuation. Use `assert_eq!` when the full
/// rendered output is contractual.
#[macro_export]
macro_rules! assert_error_message {
    ($error:expr, $expected:expr) => {{ $crate::assert_error_message_impl(&$error.to_string(), $expected) }};
}

#[doc(hidden)]
#[track_caller]
pub fn assert_error_message_impl(error_string: &str, expected: &str) {
    let matches = error_string == expected
        || error_string.strip_prefix(expected).is_some_and(|remainder| {
            remainder.starts_with("\n\nBacktrace:\n") || remainder.starts_with("\ncaused by: ") || remainder.starts_with("\n> ")
        });
    assert!(matches, "left : {expected}\nright: {error_string}");
}

/// Installs the `#[ctor::ctor]` process-initialization function that initializes
/// `tracing` for a test binary.
///
/// `tracing` subscribers and the `tracing-core` callsite-interest cache are
/// process-global. Every unit-test and integration-test executable in a package
/// with a direct normal or dev-dependency on `tracing` must invoke this macro.
/// A target that explicitly tests tracing through a dependency must also invoke it.
/// Invoke it at module scope so a silent, always-interested subscriber is installed
/// before any test runs. Without it, `tracing` emission lines may be reported as lacking
/// test coverage even though they execute, and log capture may silently observe nothing.
/// The subscriber evaluates field expressions and formats events and span fields
/// synchronously even with no output enabled, including during mutation testing.
/// Apply the rule across declared features and platforms. Build-only dependencies,
/// procedural-macro host dependencies, and transitive presence alone do not qualify
/// a consumer. See `docs/tracing-tests.md` for the audit procedure and isolated
/// exceptions for disabled tracing and custom subscribers.
///
/// The invoking crate must have a dev-dependency on the [`ctor`](https://docs.rs/ctor)
/// crate, which supplies the expanded `#[ctor::ctor]` attribute.
///
/// Invoke it bare in an integration-test file (`tests/*.rs`). In a crate root (`lib.rs`),
/// gate it with `#[cfg(test)]` so it only affects the unit-test binary:
///
/// ```test_harness
/// #[cfg(test)]
/// testing::init_tracing!();
///
/// # #[test]
/// # fn initializes_tracing() { let _ = testing::tracing_logs::Capture::new().subscriber(); }
/// ```
#[macro_export]
macro_rules! init_tracing {
    () => {
        // The process-initialization function lives inside an anonymous `const` block so
        // its item name never collides, even if the macro is invoked more than once in the
        // same module.
        const _: () = {
            #[::ctor::ctor(unsafe)]
            fn init_tracing() {
                $crate::tracing_logs::initialize();
            }
        };
    };
}
