// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Real process-termination coverage for private allocator fatal paths.

#![expect(clippy::unwrap_used, reason = "integration-test launch and output failures should fail the test")]

use std::process::Command;

const CHILD_ENV: &str = "RALLOCATOR_FATAL_ABORT_CASE";

fn child_case(case: &str) {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "fatal_abort_child"])
        .env(CHILD_ENV, case)
        .output()
        .unwrap();
    assert!(
        rallocator::backend::private_test_util::ended_through_abort(output.status.success(), &output.stderr),
        "fatal case {case} did not end through abort\nstatus: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn fatal_invariant_terminates_the_process() {
    child_case("require");
}

#[test]
fn poisoned_publication_copy_terminates_the_process() {
    child_case("poisoned-publication-copy");
}

#[test]
fn poisoned_publisher_terminates_the_process() {
    child_case("poisoned-publisher");
}

#[test]
fn generation_overflow_terminates_the_process() {
    child_case("generation-overflow");
}

#[test]
fn poisoned_pool_terminates_the_process() {
    child_case("poisoned-pool");
}

#[test]
fn unwinding_combining_action_terminates_the_process() {
    child_case("combining-unwinding-action");
}

#[test]
fn consumed_combining_action_terminates_the_process() {
    child_case("combining-consumed-action");
}

#[test]
fn missing_range_initialization_terminates_the_process() {
    child_case("ranges-missing-initialization");
}

#[cfg(target_os = "linux")]
#[test]
fn unexpected_linux_wake_error_terminates_the_process() {
    child_case("linux-unexpected-wake-error");
}

#[cfg(target_os = "linux")]
#[test]
fn unexpected_linux_wait_error_terminates_the_process() {
    child_case("linux-unexpected-wait-error");
}

#[cfg(target_os = "macos")]
#[test]
fn timed_out_macos_wait_terminates_the_process() {
    child_case("macos-timed-out-wait");
}

#[cfg(target_os = "macos")]
#[test]
fn unexpected_macos_wait_error_terminates_the_process() {
    child_case("macos-unexpected-wait-error");
}

#[cfg(target_os = "macos")]
#[test]
fn unexpected_macos_wake_error_terminates_the_process() {
    child_case("macos-unexpected-wake-error");
}

#[cfg(target_os = "macos")]
#[test]
fn missing_macos_wake_errno_terminates_the_process() {
    child_case("macos-missing-wake-errno");
}

#[cfg(target_os = "macos")]
#[test]
fn null_macos_wake_address_terminates_the_process() {
    child_case("macos-null-wake-address");
}

#[cfg(target_os = "macos")]
#[test]
fn misaligned_macos_wake_address_terminates_the_process() {
    child_case("macos-misaligned-wake-address");
}

#[test]
fn fatal_abort_child() {
    if let Some(case) = std::env::var_os(CHILD_ENV) {
        rallocator::backend::private_test_util::run_fatal_case(case.to_str().unwrap());
    }
}
