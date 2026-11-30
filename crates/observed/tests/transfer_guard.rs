// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Contract tests for the public transfer guard.

use observed::Sink;
use observed::enrichment::{EnrichFnExt, Enrichment, EnrichmentEntry};
use static_assertions::assert_not_impl_any;

assert_not_impl_any!(observed::context::TransferGuard: Send, Sync);

struct Layer(&'static str);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, 1_i64)]
    }
}

#[test]
fn debug_does_not_disclose_context() {
    let sink = Sink::builder("transfer_guard").build();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured-secret"))();

    (|| {
        let guard = transfer.apply_current_thread();
        let debug = format!("{guard:?}");
        assert!(!debug.contains("prior-secret"));
        assert!(!debug.contains("captured-secret"));
    })
    .enrich(&sink, Layer("prior-secret"))();
}
