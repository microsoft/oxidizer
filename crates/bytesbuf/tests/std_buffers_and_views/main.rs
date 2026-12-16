// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Buffer and view behavior with the standard library enabled.

use std::sync::LazyLock;

use bytesbuf::mem::GlobalPool;

pub(crate) static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

mod test_block;
mod test_memory;

mod buffers {
    mod buf;
    mod put;
    mod writer;
}

mod views {
    mod get;
    mod read;
    mod view;
}
