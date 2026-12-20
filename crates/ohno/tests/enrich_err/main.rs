// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for error enrichment macros.

#![expect(clippy::drop_non_drop, reason = "this is test code")]

mod enrich_err;
mod util;
// Miri historically could not call `CreateIoCompletionPort` on Windows. The
// synchronous suite still provides enrichment coverage under Miri.
#[cfg(not(miri))]
mod enrich_err_async;
