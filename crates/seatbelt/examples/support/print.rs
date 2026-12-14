// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The event printer that the examples share.

use std::ops::ControlFlow;
use std::sync::Arc;

use data_privacy::RedactionEngine;
use observed::metadata::{EventDescription, FieldDescriptor};
use observed::processing::{EventProcessor, EventView, FieldValueFn};
use observed::{FlushError, Sink};

/// Returns a sink with a processor that prints each event.
pub(crate) fn print_sink() -> Sink {
    Sink::builder("example")
        .processors(vec![Arc::new(PrintProcessor(RedactionEngine::builder().build()))])
        .build()
}

/// Prints the name, the severity, the message and the log fields of each event. Then it prints the
/// metric of the event with its dimensions.
struct PrintProcessor(RedactionEngine);

impl EventProcessor for PrintProcessor {
    fn is_interested(&self, _: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        let severity = event.severity().map_or("-", |severity| severity.as_str());
        println!("[{severity}] {}", event.name());
        if let Some(message) = event.body() {
            println!("  message: {message}");
        }
        let mut dimensions = Vec::new();
        let _ = event.visit_fields(&mut |descriptor: &FieldDescriptor, value: &FieldValueFn<'_>| {
            let value = value(&self.0);
            if let Some(log) = descriptor.log() {
                println!("  {} = {value}", log.key());
            }
            if let Some(metric) = descriptor.metric() {
                dimensions.push(format!("{}={value}", metric.key()));
            }
            ControlFlow::Continue(())
        });
        if let Some(metric) = event.description().metric() {
            println!("  metric {} += 1 [{}]", metric.instrument_name(), dimensions.join(", "));
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}
