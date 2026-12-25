// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime and macro features.

mod behavior_contracts;
#[cfg(not(miri))]
mod io_failures;
#[cfg(not(miri))]
mod join_failures;
mod panic;
mod spawning;
mod test_macro;
