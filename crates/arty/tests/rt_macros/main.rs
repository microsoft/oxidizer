// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime and macro features.

mod io;
mod join_failures;
mod panic;
arty_testing::define_panic_support!();
mod spawning;
arty_testing::define_support!();

use panic_support as runtime_support;
