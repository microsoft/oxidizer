// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public contracts for the thread-bound transfer guard.

use std::panic::{RefUnwindSafe, UnwindSafe};

use observed::Sink;
use observed::context::TransferGuard;
use observed::enrichment::{EnrichFnExt, Enrichment, EnrichmentEntry};
use static_assertions::assert_not_impl_any;

// Sink state can contain user code and restoration is thread-bound.
assert_not_impl_any!(TransferGuard: Send, Sync, RefUnwindSafe, UnwindSafe);

struct Layer(&'static str, i64);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, self.1)]
    }
}

#[test]
fn transfer_guard_debug_does_not_disclose_context() {
    let sink = Sink::builder("transfer_guard_contract").build();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured-secret", 1))();

    (|| {
        let guard = transfer.apply_current_thread();
        let debug = format!("{guard:?}");
        assert!(!debug.contains("prior-secret"));
        assert!(!debug.contains("captured-secret"));
    })
    .enrich(&sink, Layer("prior-secret", 2))();
}
