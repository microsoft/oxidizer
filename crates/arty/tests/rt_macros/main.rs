// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime and macro features.

mod io;
mod join_failures;
mod panic;
mod panic_support;
mod spawning;
mod support;

use panic_support as runtime_support;
