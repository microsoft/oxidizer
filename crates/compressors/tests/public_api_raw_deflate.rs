// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Raw deflate contracts when the zlib feature is disabled.

#[cfg(not(feature = "zlib"))]
use bytesbuf::mem::GlobalPool;
#[cfg(not(feature = "zlib"))]
use compressors::Resources;
#[cfg(not(feature = "zlib"))]
use compressors::format::Format;

#[cfg(not(feature = "zlib"))]
#[test]
fn raw_deflate_pool_restores_raw_headers_without_the_zlib_feature() {
    let resources = Resources::new(GlobalPool::new()).with_pool_capacity(1);
    let plain = b"raw deflate must retain its framing when a pooled decompressor is reset";
    let compressed = compressors::format::compress(Format::Deflate, plain.as_slice(), &resources).unwrap();
    for _ in 0..3 {
        let decoded = compressors::format::decompress(Format::Deflate, compressed.clone(), &resources).unwrap();
        assert_eq!(decoded.to_vec(), plain);
    }
}
