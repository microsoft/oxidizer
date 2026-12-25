// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A dropped builder releases written values and ignores unwritten chunks.

#![cfg(feature = "std")]

use std::sync::atomic::{AtomicUsize, Ordering};

use coseva_unsafe::sync::DisjointVecBuilder;

struct Counted<'a>(&'a AtomicUsize);

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn dropping_a_partial_builder_with_empty_chunks_drops_each_written_value_once() {
    let drops = AtomicUsize::new(0);
    let builder = DisjointVecBuilder::from_chunk_lens(&[0, 2, 0, 1]);
    builder.write_chunk(0, vec![]);
    builder.write_chunk(1, vec![Counted(&drops), Counted(&drops)]);
    builder.write_chunk(2, vec![]);
    drop(builder);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
}
