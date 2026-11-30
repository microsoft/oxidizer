// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pins trait contracts that protect Internity's serialization boundary.

use internity::Sym;
#[cfg(feature = "std")]
use internity::ThreadedLexicon;
use serde::Serialize;
use serde::de::Deserialize;
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(Sym: Serialize, Deserialize<'static>);

#[cfg(feature = "std")]
assert_not_impl_any!(ThreadedLexicon: Serialize);
