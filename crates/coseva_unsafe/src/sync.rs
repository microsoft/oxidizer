// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe concurrency primitives used by `coseva::parallel`.
//!
//! All `unsafe` memory management lives here behind safe, panic-safe APIs so
//! the `coseva` crate can keep `#![forbid(unsafe_code)]`.

mod disjoint_vec_builder;
#[cfg(test)]
#[path = "sync_model_atomics.rs"]
#[cfg_attr(coverage_nightly, coverage(off))]
mod model_atomics;
mod spsc;

pub use disjoint_vec_builder::DisjointVecBuilder;
#[cfg(test)]
use spsc::{RECEIVER_CLOSED, RECV_WAITING, SEND_WAITING, SENDER_CLOSED, SpscState};
pub use spsc::{SpscIntoIter, SpscReceiver, SpscRecvError, SpscSender, SpscTryRecvError, SpscTrySendError, spsc_channel};

#[cfg(test)]
#[path = "sync_tests.rs"]
mod focused_tests;
