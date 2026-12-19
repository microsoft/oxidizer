// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the OpenTelemetry sink.

#![allow(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod event_processors;
mod log_sampling;
mod sink_builder;
mod support;
