// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the Seismograph model.

#![allow(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod common;
mod domains;
mod heaps;
mod hotspot;
mod io_cache;
mod model;
mod snapshots;
