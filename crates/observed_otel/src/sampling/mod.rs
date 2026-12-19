// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event sampling.
//!
//! An [`EventSampler`] decides whether to send each event to the destinations
//! and processors that it is added with. Add it with
//! [`crate::Builder::sampled`].

mod event_sampler;

pub(crate) use event_sampler::SamplingProcessor;
pub use event_sampler::{EventSampler, EventSamplingContext};
