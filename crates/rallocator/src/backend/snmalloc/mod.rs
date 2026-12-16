// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The Rust snmalloc port and its cooperative state observations.

#[cfg(all(feature = "private-test-util", target_os = "windows"))]
pub(crate) use hal::disable_test_crash_reporting;
#[cfg(feature = "private-test-util")]
pub(crate) use observation::{fatal_generation_overflow, fatal_poisoned_publication_copy, fatal_poisoned_publisher};
#[cfg(feature = "private-test-util")]
pub(crate) use thread::fatal_poisoned_pool;

pub(crate) use crate::backend::abort;
mod allocator;
mod buddy;
mod classes;
mod combining;
mod core;
mod hal;
mod observation;
mod pagemap;
mod ranges;
mod remote;
mod snapshot;
mod thread;

/// Runs one fatal snmalloc backend fixture in the dedicated child process.
#[cfg(feature = "private-test-util")]
pub(crate) fn run_fatal_case(case: &str) -> ! {
    match case {
        "combining-unwinding-action" => combining::fatal_unwinding_action(),
        "combining-consumed-action" => combining::fatal_consumed_action(),
        "ranges-missing-initialization" => ranges::fatal_missing_initialization(),
        #[cfg(target_os = "linux")]
        "linux-unexpected-wake-error" => hal::fatal_linux_unexpected_wake_error(),
        #[cfg(target_os = "linux")]
        "linux-unexpected-wait-error" => hal::fatal_linux_unexpected_wait_error(),
        #[cfg(target_os = "macos")]
        "macos-timed-out-wait" => hal::fatal_macos_timed_out_wait(),
        #[cfg(target_os = "macos")]
        "macos-unexpected-wait-error" => hal::fatal_macos_unexpected_wait_error(),
        #[cfg(target_os = "macos")]
        "macos-unexpected-wake-error" => hal::fatal_macos_unexpected_wake_error(),
        #[cfg(target_os = "macos")]
        "macos-missing-wake-errno" => hal::fatal_macos_missing_wake_errno(),
        #[cfg(target_os = "macos")]
        "macos-null-wake-address" => hal::fatal_macos_null_wake_address(),
        #[cfg(target_os = "macos")]
        "macos-misaligned-wake-address" => hal::fatal_macos_misaligned_wake_address(),
        _ => std::process::exit(3),
    }
}

pub use allocator::Snmalloc;

#[cfg(test)]
pub(super) fn has_current_owner() -> bool {
    let mut present = false;
    thread::observe_current(|_| present = true);
    present
}
