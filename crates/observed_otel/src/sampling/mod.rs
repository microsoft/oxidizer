// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Log sampling after enrichment and redaction.
//!
//! Attach a [`LogSampler`] through [`crate::Builder::log_sampler`] or
//! [`crate::ProcessorBuilder::log_sampler`]. A returned [`SamplingBatch`] is
//! sent to the sink's log destinations.

mod batch;
mod log;

pub use batch::SamplingBatch;
pub use log::{LogSampler, LogSamplingContext};
