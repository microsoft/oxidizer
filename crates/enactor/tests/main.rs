// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the public API of enactor.

#![allow(clippy::renamed_function_params, reason = "test actors name the parameter after its message type")]

mod ask_timeout;
mod basic;
mod context;
mod exit;
mod lifecycle;
mod on_start;
mod pinning;
mod receive_loop;
mod spawn_from;
mod spawn_location;
mod stream;
mod supervision;
mod supervisor_events;
mod support;
mod timers;
