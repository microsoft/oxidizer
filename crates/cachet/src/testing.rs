// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Shared providers for the crate's unit tests.

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;

/// Supplies the one general-purpose provider used by the unit-test binary.
pub(crate) static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
