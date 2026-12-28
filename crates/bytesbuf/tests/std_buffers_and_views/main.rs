// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Buffer and view behavior with the standard library enabled.

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;
use bytesbuf_testing::define_test_memory;

pub(crate) static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

define_test_memory!();

mod buffers {
    mod writer;
}

mod views {
    mod read;
}
