// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the tracing bridge.

#![allow(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

testing::init_tracing!();

mod early_filter;
mod sink_builder;
mod support;
