// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-independent buffer and view behavior.

use bytesbuf_testing::define_test_memory;

mod block_ref;
mod test_block;
define_test_memory!();

mod buffers {
    mod buf;
    mod put;
}

mod views {
    mod from_vec;
    mod get;
    mod view;
}
