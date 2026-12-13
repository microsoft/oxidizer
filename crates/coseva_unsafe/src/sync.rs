// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe concurrency primitives used by `coseva::parallel`.
//!
//! All `unsafe` memory management lives here behind safe, panic-safe APIs so
//! the `coseva` crate can keep `#![forbid(unsafe_code)]`.

mod disjoint_vec_builder;
#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod model_atomics;
mod spsc;

pub use disjoint_vec_builder::DisjointVecBuilder;
#[cfg(test)]
use spsc::{RECEIVER_CLOSED, RECV_WAITING, SEND_WAITING, SENDER_CLOSED, SendWaitState, SpscState};
pub use spsc::{SpscIntoIter, SpscReceiver, SpscRecvError, SpscSender, SpscTryRecvError, SpscTrySendError, spsc_channel};

pub(super) fn short_type_name<T>() -> &'static str {
    let full = core::any::type_name::<T>();
    let without_generics = full.split('<').next().expect("type_name is non-empty");
    without_generics.rsplit("::").next().expect("type_name is non-empty")
}

#[cfg(test)]
mod focused_tests;
