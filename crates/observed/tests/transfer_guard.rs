// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread affinity and debug privacy of the public transfer guard.

use std::panic::{RefUnwindSafe, UnwindSafe};

use observed::Sink;
use observed::enrichment::{EnrichFnExt as _, Enrichment, EnrichmentEntry};
use static_assertions::assert_not_impl_any;
use tick::SimpleClock;

assert_not_impl_any!(observed::context::TransferGuard: Send, Sync);
// The held restoration state does not promise unwind safety.
assert_not_impl_any!(observed::context::TransferGuard: UnwindSafe, RefUnwindSafe);

struct Layer(&'static str, i64);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, self.1)]
    }
}

#[test]
fn transfer_guard_debug_does_not_disclose_context() {
    let sink = Sink::builder("transfer_guard").clock(SimpleClock::new_frozen()).build();
    let transfer = (|| sink.transfer_context()).enrich(&sink, Layer("captured-secret", 1))();

    (|| {
        let guard = transfer.apply_current_thread();
        let debug = format!("{guard:?}");
        assert!(!debug.contains("prior-secret"));
        assert!(!debug.contains("captured-secret"));
    })
    .enrich(&sink, Layer("prior-secret", 2))();
}
