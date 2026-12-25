// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The Rust snmalloc port and its cooperative state observations.

#[cfg(test)]
pub(crate) use combining::{fatal_consumed_action, fatal_unwinding_action};
#[cfg(all(test, target_os = "windows"))]
pub(crate) use hal::disable_test_crash_reporting;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use hal::{fatal_linux_unexpected_wait_error, fatal_linux_unexpected_wake_error};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use hal::{
    fatal_macos_misaligned_wake_address, fatal_macos_missing_wake_errno, fatal_macos_null_wake_address, fatal_macos_timed_out_wait,
    fatal_macos_unexpected_wait_error, fatal_macos_unexpected_wake_error,
};
#[cfg(test)]
pub(crate) use observation::{fatal_generation_overflow, fatal_poisoned_publication_copy, fatal_poisoned_publisher};
#[cfg(test)]
pub(crate) use ranges::fatal_missing_initialization;
#[cfg(test)]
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

pub use allocator::Snmalloc;

#[cfg(test)]
pub(super) fn has_current_owner() -> bool {
    let mut present = false;
    thread::observe_current(|_| present = true);
    present
}
