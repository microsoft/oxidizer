// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests behavior through the public API.

use bytesbuf::mem::MemoryShared;
use bytesbuf::mem::testing::TransparentMemory;
use static_assertions::assert_impl_all;
use thread_aware::ThreadAware;

assert_impl_all!(TransparentMemory: MemoryShared, ThreadAware);

#[test]
fn smoke_test() {
    let memory = TransparentMemory::new();

    let mut buf = memory.reserve(0);
    assert_eq!(buf.len(), 0);
    assert_eq!(buf.capacity(), 0);

    buf = memory.reserve(1313);

    assert_eq!(buf.capacity(), 1313);

    buf.put_byte_repeated(3, 1313);

    let data = buf.consume_all();

    assert_eq!(data.len(), 1313);
    assert_eq!(data.first_slice().len(), 1313);
}
