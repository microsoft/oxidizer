// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for error enrichment macros.

#![expect(clippy::drop_non_drop, reason = "this is test code")]

mod enrich_err;
mod enrich_err_async;
mod util;
