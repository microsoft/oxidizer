// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime and macro features.

mod behavior_contracts;
mod io;
mod join_failures;
mod panic;
mod test_macro;
arty_testing::define_panic_support!();
mod spawning;
arty_testing::define_support!();

use panic_support as runtime_support;
