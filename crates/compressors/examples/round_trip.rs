// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compresses and decompresses a complete buffer.

use bytesbuf::mem::GlobalPool;
use compressors::format::Format;
use compressors::{Resources, Result, gzip};

fn main() -> Result<()> {
    // Input views and output buffers use this provider. Reusable engines return to its pool.
    let resources = Resources::builder(GlobalPool::new().into()).build();
    let original = b"the quick brown fox jumps over the lazy dog. ".repeat(64);

    let compressed = gzip::compress(&*original, &resources)?;
    let decompressed = gzip::decompress(compressed.clone(), &resources)?;

    assert_eq!(decompressed.to_vec(), original);
    println!("gzip: {} -> {} bytes", original.len(), compressed.len());

    // Process the same payload with a format selected at run time.
    for &format in Format::ALL {
        let compressed = compressors::format::compress(format, &*original, &resources)?;
        let decompressed = compressors::format::decompress(format, compressed.clone(), &resources)?;

        assert_eq!(decompressed.to_vec(), original);
        println!("{format:?}: {} bytes", compressed.len());
    }

    Ok(())
}
