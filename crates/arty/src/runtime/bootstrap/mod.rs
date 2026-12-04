// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime assembly and startup.
//!
//! Startup builds the dispatcher without workers, and then calls `Pool::start`. The pool attaches
//! the async workers through the thread registry, and `build` returns when `start` returns.

mod startup;

pub(crate) use startup::build;
