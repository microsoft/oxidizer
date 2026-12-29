// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pins serialization contracts for the `std`-enabled threaded lexicon.

use internity::ThreadedLexicon;
use serde::Serialize;
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(ThreadedLexicon: Serialize);
