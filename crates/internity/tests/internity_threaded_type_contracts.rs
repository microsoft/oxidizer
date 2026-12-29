// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pins serialization contracts for the `std`-enabled threaded lexicon.

use internity::{Reader, ThreadedLexicon};
use serde::Serialize;
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(ThreadedLexicon: Serialize);

#[test]
fn from_iter_resolves_with_small_size_hint() {
    let lexicon: ThreadedLexicon = core::iter::once("same").collect();
    let symbol = lexicon.get("same").unwrap();

    assert_eq!(lexicon.freeze().resolve(symbol), "same");
}
