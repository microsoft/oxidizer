// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime and macro features.

use arty_testing::{define_panic_support, define_support};

mod behavior_contracts;
mod join_failures;
mod panic;
mod spawning;
mod test_macro;

define_panic_support!();
define_support!();

// Panic suites use this fixture because `TaskPanic::ignore()` keeps the
// runtime available after intentional task panics.
use panic_support as runtime_support;
