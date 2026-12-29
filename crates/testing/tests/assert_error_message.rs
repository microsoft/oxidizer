// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Error-message assertion contract.

testing::init_tracing!();

#[test]
fn macro_accepts_an_exact_match() {
    testing::assert_error_message!("expected message", "expected message");
}

#[test]
#[should_panic]
fn macro_rejects_a_mismatched_message() {
    testing::assert_error_message!("actual message", "expected message");
}

#[test]
#[should_panic]
fn implementation_rejects_an_unrelated_continuation() {
    testing::assert_error_message_impl("base mismatch", "base");
}

#[test]
fn implementation_accepts_a_backtrace_continuation() {
    testing::assert_error_message_impl("base\n\nBacktrace:\n at ...", "base");
}

#[test]
fn implementation_accepts_a_caused_by_continuation() {
    testing::assert_error_message_impl("base\ncaused by: inner", "base");
}

#[test]
fn implementation_accepts_an_error_trace_continuation() {
    testing::assert_error_message_impl("base\n> trace entry", "base");
}
