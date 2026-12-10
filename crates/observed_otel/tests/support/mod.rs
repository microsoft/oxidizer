// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed_destination_core::{DestinationResult, MetricDestination};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, MeterProviderBuilder, PeriodicReader};

/// An in-memory metric destination that exports only when its provider flushes or shuts down.
///
/// `memory_metrics` also exports on a timer that `OTEL_METRIC_EXPORT_INTERVAL` sets, which can add
/// export batches that a test does not expect.
#[derive(Debug)]
pub(crate) struct FlushedMetrics(pub(crate) InMemoryMetricExporter);

impl MetricDestination for FlushedMetrics {
    fn register(self, builder: MeterProviderBuilder) -> DestinationResult<MeterProviderBuilder> {
        // At the maximum interval, the timer never starts an export. An explicit interval also overrides the environment variable.
        let reader = PeriodicReader::builder(self.0).with_interval(Duration::MAX).build();
        Ok(builder.with_reader(reader))
    }
}
