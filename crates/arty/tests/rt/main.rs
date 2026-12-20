// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty integration tests that require the runtime feature.

use arty_testing::{define_panic_support, define_support};

mod builder_contracts;
mod relocation;
mod runtime_contracts;
mod runtime_hooks;
mod thread_teardown;
mod worker_pool;
mod worker_wait_guards;

define_panic_support!();
define_support!();
