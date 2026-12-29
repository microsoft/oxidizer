// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event sampling.
//!
//! An [`EventSampler`] decides which events to send to the destinations
//! and processors that it is added with. Add it with
//! [`crate::Builder::sampled`].

mod batch;
mod captured_event;
mod event_sampler;

pub use batch::SamplingBatch;
pub(crate) use event_sampler::{BuiltProcessor, SamplingProcessor};
pub use event_sampler::{EventSampler, EventSamplingContext};
