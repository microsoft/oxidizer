// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Copies of emitted events that an event sampler holds to send later.

use std::any::TypeId;
use std::borrow::Cow;
use std::ops::ControlFlow;
use std::time::SystemTime;

use data_privacy::RedactionEngine;
use observed::Value;
use observed::interop::DynEvent;
use observed::metadata::{EventDescription, FieldDescriptor, LogDescription, LogFieldEntry, MetricDescription, MetricFieldEntry};
use observed::processing::{EventView, FieldValueFn, FieldVisitorFn};

/// A copy of an emitted event with its fields and visible enrichments,
/// redacted with one engine.
#[derive(Clone)]
pub(super) struct CapturedEvent {
    name: &'static str,
    body: Option<Cow<'static, str>>,
    source_file: Option<Cow<'static, str>>,
    source_line: Option<u32>,
    source_crate: Option<Cow<'static, str>>,
    timestamp: SystemTime,
    type_id: Option<TypeId>,
    log: Option<LogDescription>,
    contains_metrics: bool,
    disabled: bool,
    // `None` for an event without metric settings, because they are large.
    metrics: Option<Box<CapturedMetrics>>,
    // The redacted event fields, followed by the redacted visible enrichments.
    values: Box<[CapturedValue]>,
    // The number of event fields at the start of `values`.
    field_count: usize,
}

#[derive(Clone)]
struct CapturedValue {
    field_name: &'static str,
    log: Option<LogFieldEntry>,
    value: Value,
}

#[derive(Clone, Default)]
struct CapturedMetrics {
    event: Option<MetricDescription>,
    // The metric settings of the values that have them, with their indices in
    // `CapturedEvent::values`, in order.
    values: Vec<(usize, MetricFieldEntry)>,
}

impl CapturedEvent {
    /// Copies `view`, redacting each value with `engine`.
    pub(super) fn capture(view: &EventView<'_>, engine: &RedactionEngine) -> Self {
        // Count the values first, so that the list of values is allocated once.
        let mut count = 0;
        let mut count_value = |_: &FieldDescriptor, _: &FieldValueFn<'_>| {
            count += 1;
            ControlFlow::Continue(())
        };
        let _ = view.visit_fields(&mut count_value);
        let _ = view.visit_enrichments(&mut count_value);

        let description = view.description();
        let mut metrics = description.metric().map(|&event| {
            Box::new(CapturedMetrics {
                event: Some(event),
                values: Vec::new(),
            })
        });
        let mut values = Vec::with_capacity(count);
        let mut capture_value = |descriptor: &FieldDescriptor, getter: &FieldValueFn<'_>| {
            if let Some(metric) = descriptor.metric() {
                metrics.get_or_insert_default().values.push((values.len(), *metric));
            }
            values.push(CapturedValue {
                field_name: descriptor.field_name(),
                log: descriptor.log().copied(),
                value: getter(engine),
            });
            ControlFlow::Continue(())
        };
        let mut field_count = 0;
        let _ = view.visit_fields(&mut |descriptor: &FieldDescriptor, getter: &FieldValueFn<'_>| {
            field_count += 1;
            capture_value(descriptor, getter)
        });
        let _ = view.visit_enrichments(&mut capture_value);

        Self {
            name: view.name(),
            body: view.body(),
            source_file: view.source_file(),
            source_line: view.source_line(),
            source_crate: view.source_crate(),
            timestamp: view.timestamp(),
            type_id: description.type_id(),
            log: description.log().copied(),
            contains_metrics: description.contains_metrics(),
            disabled: description.is_disabled(),
            metrics,
            values: values.into_boxed_slice(),
            field_count,
        }
    }

    /// Returns a view of the copy with the original event time.
    pub(super) fn as_view(&self) -> EventView<'_> {
        EventView::new_synthetic(self, self.timestamp)
    }

    /// Returns the value of the event field with this name.
    pub(super) fn field_value(&self, name: &str) -> Option<Value> {
        self.values[..self.field_count]
            .iter()
            .find(|captured| captured.field_name == name)
            .map(|captured| captured.value.clone())
    }

    /// Returns the value of the innermost enrichment entry with this key.
    pub(super) fn enrichment_value(&self, key: &str) -> Option<Value> {
        // Entries were copied outermost first, so the last match is the
        // innermost one.
        self.values[self.field_count..]
            .iter()
            .rev()
            .find(|captured| captured.field_name == key)
            .map(|captured| captured.value.clone())
    }
}

impl DynEvent for CapturedEvent {
    fn name(&self) -> &'static str {
        self.name
    }

    fn body(&self) -> Option<Cow<'static, str>> {
        self.body.clone()
    }

    fn source_file(&self) -> Option<Cow<'static, str>> {
        self.source_file.clone()
    }

    fn source_line(&self) -> Option<u32> {
        self.source_line
    }

    fn source_crate(&self) -> Option<Cow<'static, str>> {
        self.source_crate.clone()
    }

    fn description(&self) -> EventDescription {
        let event_metric = self.metrics.as_ref().and_then(|metrics| metrics.event);
        EventDescription::new(
            self.name,
            self.type_id,
            self.log,
            event_metric,
            self.contains_metrics,
            self.disabled,
        )
    }

    fn visit_fields(&self, visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        // A view of the copy has no enrichments, so the copied enrichments
        // are visited with the fields.
        let mut metrics = self.metrics.iter().flat_map(|metrics| &metrics.values).peekable();
        for (index, captured) in self.values.iter().enumerate() {
            let metric = metrics
                .next_if(|(metric_index, _)| *metric_index == index)
                .map(|(_, metric)| *metric);
            let descriptor = FieldDescriptor::new(captured.field_name, captured.log, metric);
            // The value was redacted when the copy was made, so the redactor
            // that the destination passes here is not used.
            let getter = |_: &dyn data_privacy::Redactor| captured.value.clone();
            visitor(&descriptor, &getter)?;
        }
        ControlFlow::Continue(())
    }
}
