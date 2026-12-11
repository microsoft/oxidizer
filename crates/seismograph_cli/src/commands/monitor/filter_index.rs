// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use seismograph_rallocator::callers::AddressLookup;

use super::data::{AllocationCounters, CaptureMetadata, CapturedSnapshot};
use super::filter::FilterSpec;

/// Shared capture model used to build filtered models.
pub(super) struct FilterIndex {
    model: seismograph_model::Model,
    addresses: Vec<AddressLookup>,
    address_index: OnceLock<HashMap<u64, usize>>,
}

impl FilterIndex {
    pub(super) fn lookup_address(&self, address: u64) -> Option<&AddressLookup> {
        let index = self.address_index.get_or_init(|| {
            let mut map = HashMap::with_capacity(self.addresses.len());
            for (position, lookup) in self.addresses.iter().enumerate() {
                map.insert(lookup.address, position);
            }
            map
        });
        index.get(&address).map(|&position| &self.addresses[position])
    }

    pub(super) fn with_model(model: seismograph_model::Model, addresses: Vec<AddressLookup>) -> Self {
        Self {
            model,
            addresses,
            address_index: OnceLock::new(),
        }
    }

    pub(super) fn render(self: &Arc<Self>, filter: &FilterSpec) -> Box<CapturedSnapshot> {
        let model = self
            .model
            .filter(filter)
            .expect("the complete model validated every event used by a filtered model");
        self.capture_with_model(model)
    }

    pub(super) fn capture(self: &Arc<Self>) -> Box<CapturedSnapshot> {
        self.capture_with_model(self.model.clone())
    }

    fn capture_with_model(self: &Arc<Self>, model: seismograph_model::Model) -> Box<CapturedSnapshot> {
        let metadata = Self::metadata(&model);
        let heap_error = super::snapshot::heap_error(&model);
        Box::new(CapturedSnapshot {
            model,
            heap_error,
            hotspots: OnceLock::new(),
            metadata,
            captured_at: None,
            captured_instant: None,
            filter_index: Some(Arc::clone(self)),
            ui: super::data::UiQueries::default(),
        })
    }

    fn metadata(model: &seismograph_model::Model) -> CaptureMetadata {
        let events = model.capture().events().summary();
        CaptureMetadata {
            allocation_counters: Some(AllocationCounters {
                // usize always fits in u64 on every supported Rust target.
                // #[gamma::skip(expr.decrement, reason = "The u64::MAX fallback is unreachable because usize is never wider than u64.")]
                thread_count: u64::try_from(model.allocations().owners().len()).unwrap_or(u64::MAX),
                // Complete models always retain the source-reported event total.
                // #[gamma::skip(literal.int_increment, reason = "Model::from_snapshot always constructs the complete event collection with reported = Some(total_events).")]
                total_events: events.reported.unwrap_or(0),
                // usize always fits in u64 on every supported Rust target.
                // #[gamma::skip(expr.decrement, reason = "The u64::MAX fallback is unreachable because usize is never wider than u64.")]
                retained_events: u64::try_from(model.allocations().records().len()).unwrap_or(u64::MAX),
                // Complete models always retain the source-reported overwritten-event total.
                // #[gamma::skip(literal.int_increment, reason = "Model::from_snapshot always constructs the complete event collection with lost = Some(lost_events).")]
                lost_events: events.lost.unwrap_or(0),
            }),
        }
    }
}
