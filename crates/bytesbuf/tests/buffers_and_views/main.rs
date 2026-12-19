// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-independent buffer and view behavior.

mod block_ref;
mod test_block;
bytesbuf_testing::define_test_memory!();

mod buffers {
    mod buf;
    mod put;
}

mod views {
    mod from_vec;
    mod get;
    mod view;
}
