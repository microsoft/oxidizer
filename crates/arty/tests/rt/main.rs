// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime feature.

use arty_testing::{define_panic_support, define_support};

mod builder_contracts;
mod join_failures;
mod panic;
mod relocation;
mod runtime_contracts;
mod runtime_hooks;
mod spawning;
mod thread_teardown;
mod time;
mod worker_pool;
mod worker_wait_guards;

define_panic_support!();
define_support!();

use panic_support as runtime_support;
