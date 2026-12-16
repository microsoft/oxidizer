// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests behavior through the public API.

use bytes::Buf;
use new_zealand::nz;

use crate::conversions::test_memory::TestMemory;

#[test]
fn buf_compat() {
    let memory = TestMemory::with_block_size(nz!(25));

    // 25 x 4
    let mut buf = memory.reserve(100);
    buf.put_byte_repeated(0x44, 100);

    let mut bytes = buf.consume_all();

    assert_eq!(Buf::remaining(&bytes), 100);

    let chunk = Buf::chunk(&bytes);
    assert_eq!(chunk.len(), 25);
    assert_eq!(chunk, &[0x44; 25]);

    Buf::advance(&mut bytes, 20);

    let chunk = Buf::chunk(&bytes);
    assert_eq!(chunk.len(), 5);
    assert_eq!(chunk, &[0x44; 5]);

    Buf::advance(&mut bytes, 5);

    let chunk = Buf::chunk(&bytes);
    assert_eq!(chunk.len(), 25);
    assert_eq!(chunk, &[0x44; 25]);

    Buf::advance(&mut bytes, 5);
}
