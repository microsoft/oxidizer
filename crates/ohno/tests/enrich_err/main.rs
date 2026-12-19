// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for error enrichment macros.

#![expect(clippy::drop_non_drop, reason = "this is test code")]

#[macro_use]
mod util;
mod enrich_err;
#[cfg(not(miri))]
mod enrich_err_async;
