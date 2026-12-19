// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Feature-independent buffer and view behavior.

mod test_block;
bytesbuf_testing::define_test_memory!();

mod buffers {
    mod buf;
    mod put;
}

mod views {
    mod get;
    mod view;
}
