// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pins trait contracts that protect Internity's serialization boundary.

#![cfg(feature = "serde")]

use internity::Sym;
use serde::Serialize;
use serde::de::{Deserialize, DeserializeOwned};
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(Sym: Serialize, Deserialize<'static>, DeserializeOwned);

#[cfg(feature = "std")]
assert_not_impl_any!(internity::ThreadedLexicon: Serialize);
