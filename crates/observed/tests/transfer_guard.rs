// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests the default-feature contract for transfer restoration guards.

use std::panic::{RefUnwindSafe, UnwindSafe};

use observed::Sink;
use observed::context::TransferGuard;
use observed::enrichment::{EnrichFnExt as _, Enrichment, EnrichmentEntry};
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(TransferGuard: Send, Sync);
// Enrichment values can wrap user-owned interior mutability. The guard must
// retain the caller's unwind-safety boundary instead of claiming one itself.
assert_not_impl_any!(TransferGuard: UnwindSafe, RefUnwindSafe);

struct Layer(&'static str, i64);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, self.1)]
    }
}

#[test]
fn debug_does_not_disclose_context() {
    let sink = Sink::builder("transfer_guard_test").build();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured-secret", 1))();

    (|| {
        let guard = transfer.apply_current_thread();
        let debug = format!("{guard:?}");
        assert!(!debug.contains("prior-secret"));
        assert!(!debug.contains("captured-secret"));
    })
    .enrich(&sink, Layer("prior-secret", 2))();
}
