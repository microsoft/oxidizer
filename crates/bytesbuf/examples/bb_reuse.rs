// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Showcases how you can easily and cheaply reuse `BytesView` in part or whole.

use bytesbuf::{BytesBuf, BytesView};

fn main() {
    let hello_world = BytesBuf::from_slice(b"Hello, world!").into_view();

    inspect_bytes(&hello_world);

    let hello = hello_world.range(0..5);
    let world = hello_world.range(7..12);

    inspect_bytes(&hello);
    inspect_bytes(&world);

    let hello_world_reconstructed = BytesView::from_views([hello, world]);

    inspect_bytes(&hello_world_reconstructed);

    let mut buf = BytesBuf::with_capacity(1024);

    buf.put_slice(b"The quick brown fox says \"");
    buf.put_bytes(hello_world_reconstructed);
    buf.put_slice(b"\" and jumps over the lazy dog.");

    let fox_story = buf.into_view();

    inspect_bytes(&fox_story);
}

fn inspect_bytes(bytes: &BytesView) {
    let len = bytes.len();
    let mut slice_lengths = Vec::new();

    // We need to mutate the view to slide our inspection window over it, so we clone it.
    // Cloning a view is a cheap zero-copy operation; do not hesitate to do it when needed.
    let mut bytes = bytes.clone();

    while !bytes.is_empty() {
        let slice = bytes.first_slice();
        slice_lengths.push(slice.len());

        // We have completed processing this slice. All we wanted was to know its length.
        // We can now mark this slice as consumed, revealing the next slice for inspection.
        bytes.advance(slice.len());
    }

    println!("Inspected a view over {len} bytes with slice lengths: {slice_lengths:?}");
}
