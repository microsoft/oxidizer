// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A dropped builder releases written values and ignores unwritten chunks.

#![cfg(feature = "std")]

use std::cell::Cell;
use std::rc::Rc;

use coseva_unsafe::sync::DisjointVecBuilder;
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_impl_all!(DisjointVecBuilder<Cell<u8>>: Send, Sync);
assert_not_impl_any!(DisjointVecBuilder<Rc<u8>>: Send, Sync);

struct Counted<'a>(&'a Cell<usize>);

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn dropping_a_partial_builder_with_empty_chunks_drops_each_written_value_once() {
    let first_drops = Cell::new(0);
    let second_drops = Cell::new(0);
    let builder = DisjointVecBuilder::from_chunk_lens(&[0, 2, 0, 1]);
    builder.write_chunk(0, vec![]);
    builder.write_chunk(1, vec![Counted(&first_drops), Counted(&second_drops)]);
    builder.write_chunk(2, vec![]);
    drop(builder);
    assert_eq!(first_drops.get(), 1);
    assert_eq!(second_drops.get(), 1);
}
