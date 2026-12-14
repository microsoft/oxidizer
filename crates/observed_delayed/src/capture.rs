// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event capture and replay machinery for the delayed processor.
//!
//! Provides [`CapturedEvent`] which snapshots an emitted event (fields,
//! enrichments, metadata) after applying redaction at capture time via a
//! caller-supplied [`RedactionEngine`](data_privacy::RedactionEngine).
//! On replay the captured values are emitted as plain unredacted values —
//! redaction has already been applied.

use std::borrow::Cow;
use std::ops::ControlFlow;
use std::time::SystemTime;

use observed::Value;
use observed::interop::DynEvent;
use observed::metadata::{EventDescription, FieldDescriptor, LogFieldEntry, MetricDescription, MetricFieldEntry};
use observed::processing::{EventView, FieldValueFn, FieldVisitorFn};

/// A snapshot of an emitted event together with its enrichment context.
///
/// Field values have already been redacted at capture time using the
/// caller-supplied [`RedactionEngine`](data_privacy::RedactionEngine).
/// On replay they are emitted as plain unredacted values.
pub(super) struct CapturedEvent {
    name: &'static str,
    body: Option<Cow<'static, str>>,
    source_file: Option<Cow<'static, str>>,
    source_line: Option<u32>,
    source_crate: Option<Cow<'static, str>>,
    description: EventDescription,
    timestamp: SystemTime,
    /// Original event fields followed by enrichment entries, all flattened
    /// into a single list. Each entry preserves its per-signal routing.
    /// Values are already redacted.
    attributes: Box<[CapturedAttribute]>,
}

struct CapturedAttribute {
    name: &'static str,
    log_key: Option<&'static str>,
    metric: Option<CapturedMetricRouting>,
    /// Already-redacted value.
    value: Value,
}

struct CapturedMetricRouting {
    key: &'static str,
    instrument: Option<MetricDescription>,
}

impl CapturedEvent {
    /// Captures an event for later replay, applying redaction at the capture boundary.
    pub(super) fn capture(view: &EventView<'_>, engine: &data_privacy::RedactionEngine) -> Self {
        let mut attributes = Vec::new();
        let mut visit = |desc: &FieldDescriptor, getter: &FieldValueFn<'_>| {
            attributes.push(CapturedAttribute::capture(desc, getter, engine));
            ControlFlow::Continue(())
        };
        let _ = view.visit_fields(&mut visit);
        let _ = view.visit_enrichments(&mut visit);

        Self {
            name: view.name(),
            body: view.body(),
            source_file: view.source_file(),
            source_line: view.source_line(),
            source_crate: view.source_crate(),
            description: view.description(),
            timestamp: view.timestamp(),
            attributes: attributes.into_boxed_slice(),
        }
    }

    /// Builds a synthetic event view for replay.
    ///
    /// The view exposes no enrichments (those were flattened into
    /// `attributes` at capture time) and reuses the original timestamp.
    pub(super) fn as_view(&self) -> EventView<'_> {
        EventView::new_synthetic(self, self.timestamp)
    }
}

impl CapturedAttribute {
    fn capture(desc: &FieldDescriptor, getter: &FieldValueFn<'_>, engine: &data_privacy::RedactionEngine) -> Self {
        // Invoke the getter with the real redaction engine. Classified fields
        // are redacted now; the resulting value is stored as plain data.
        let value = getter(engine);

        Self {
            name: desc.field_name(),
            log_key: desc.log().map(LogFieldEntry::key),
            metric: desc.metric().map(|m| CapturedMetricRouting {
                key: m.key(),
                instrument: m.instrument_description().copied(),
            }),
            value,
        }
    }

    fn descriptor(&self) -> FieldDescriptor {
        let log = self.log_key.map(LogFieldEntry::new);
        let metric = self.metric.as_ref().map(|m| match m.instrument {
            Some(desc) => MetricFieldEntry::instrument(m.key, desc),
            None => MetricFieldEntry::dimension(m.key),
        });
        FieldDescriptor::new(self.name, log, metric)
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
        self.description
    }

    fn visit_fields(&self, visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        for attr in &self.attributes {
            let desc = attr.descriptor();
            let value = attr.value.clone();
            // Values were redacted at capture time — emit as plain unredacted.
            let getter = move |_redactor: &dyn data_privacy::Redactor| -> Value { value.clone() };
            visitor(&desc, &getter)?;
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use data_privacy::RedactionEngine;
    use observed::processing::EventProcessor;
    use observed::{FlushError, Sink, SinkId, emit, event};
    use performables::arc::Arc;

    use super::*;

    #[event("delayed.capture-metadata")]
    #[info("captured fields")]
    struct CaptureEvent {
        #[unredacted]
        first: i64,
        #[unredacted]
        second: i64,
    }

    #[derive(Debug)]
    struct ReplayProbe;

    impl EventProcessor for ReplayProbe {
        fn is_interested(&self, _: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            let file = event.source_file().unwrap();
            let line = event.source_line().unwrap();
            let source_crate = event.source_crate().unwrap();
            let captured = CapturedEvent::capture(event, &RedactionEngine::builder().build());
            let replay = captured.as_view();

            assert_eq!(replay.source_file(), Some(file));
            assert_eq!(replay.source_line(), Some(line));
            assert_eq!(replay.source_crate(), Some(source_crate));
            assert_eq!(replay.timestamp(), event.timestamp());

            let mut visited = 0;
            assert_eq!(
                replay.visit_fields(&mut |_, _| {
                    visited += 1;
                    ControlFlow::Break(())
                }),
                ControlFlow::Break(())
            );
            assert_eq!(visited, 1);

            let mut visited = 0;
            assert_eq!(
                replay.visit_fields(&mut |_, _| {
                    visited += 1;
                    ControlFlow::Continue(())
                }),
                ControlFlow::Continue(())
            );
            assert_eq!(visited, 2);
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    #[test]
    fn replay_preserves_source_metadata_and_obeys_field_visitor_control_flow() {
        let sink = Sink::builder(SinkId::new("delayed-capture-metadata"))
            .clock(tick::SimpleClock::new_frozen())
            .processors(vec![Arc::into_std_arc(
                Arc::new(ReplayProbe).coerce::<dyn EventProcessor>(|arc| arc),
            )])
            .build();

        emit!(sink, CaptureEvent { first: 1, second: 2 });
    }
}
