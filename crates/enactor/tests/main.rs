// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the public API of enactor.

#![allow(clippy::renamed_function_params, reason = "test actors name the parameter after its message type")]

#[cfg(not(miri))]
// safe actor timeout behavior is covered natively and under cargo careful; basic, context, on_start, relocation, spawn_with, and supervisor_events keep enactor under Miri.
mod ask_timeout;
mod basic;
mod context;
#[cfg(not(miri))] // safe exit-drain matrices are covered natively and under cargo careful.
mod exit;
#[cfg(not(miri))] // safe lifecycle drain/stop spam tests are covered natively and under cargo careful.
mod lifecycle;
mod on_start;
#[cfg(not(miri))] // safe worker-pinning matrices are covered natively and under cargo careful.
mod pinning;
mod relocation;
#[cfg(not(miri))] // safe spawn-location diagnostics are covered natively and under cargo careful.
mod spawn_location;
mod spawn_with;
#[cfg(not(miri))] // safe stream batching tests are covered natively and under cargo careful.
mod stream;
#[cfg(not(miri))] // safe actor supervision tests are covered natively and under cargo careful.
mod supervision;
mod supervisor_events;
mod support;
#[cfg(not(miri))] // safe timer scheduling tests are covered natively and under cargo careful.
mod timers;
