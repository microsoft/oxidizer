// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread-safety contracts for single-producer, single-consumer handles.

#![cfg(feature = "std")]

use coseva_unsafe::sync::{SpscReceiver, SpscSender};
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_impl_all!(SpscSender<String>: Send);
assert_impl_all!(SpscReceiver<String>: Send);
assert_not_impl_any!(SpscSender<String>: Sync, Clone);
assert_not_impl_any!(SpscReceiver<String>: Sync, Clone);
