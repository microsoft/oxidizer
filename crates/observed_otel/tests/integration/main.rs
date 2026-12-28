// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the OpenTelemetry sink.
//!
//! Suites with compatible feature requirements share this binary so their
//! common metrics fixture is compiled once.

mod event_processors;
mod log_sampling;
mod sink_builder;
mod support;
