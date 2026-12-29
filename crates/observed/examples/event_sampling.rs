// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Samples two log processors with one decision, while the metric processor
//! receives every event.
//!
//! Run with:
//! ```sh
//! cargo run -p observed --example event_sampling
//! ```

use std::sync::Arc;

use data_privacy::{DataClass, Sensitive};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, Sink, SinkFlushError, emit, event};

const PUBLIC_DATA: DataClass = DataClass::new("example", "public");

#[event("request.completed")]
#[info("Request completed")]
#[histogram(duration_ms, name = "request.duration_ms")]
struct RequestCompleted<'a> {
    route: Sensitive<&'a str>,
    #[unredacted]
    duration_ms: f64,
}

#[event("health.check")]
#[info("Health check")]
#[counter(name = "health.check.count")]
struct HealthCheck;

#[derive(Clone, Copy)]
enum Signal {
    Log,
    Metric,
}

struct PrintingProcessor {
    name: &'static str,
    signal: Signal,
}

impl PrintingProcessor {
    fn log(name: &'static str) -> Self {
        Self { name, signal: Signal::Log }
    }

    fn metric(name: &'static str) -> Self {
        Self {
            name,
            signal: Signal::Metric,
        }
    }
}

impl EventProcessor for PrintingProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        match self.signal {
            Signal::Log => description.is_log(),
            Signal::Metric => description.contains_metrics(),
        }
    }

    fn process(&self, event: &EventView<'_>) {
        println!("{} {}", self.name, event.name());
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

/// Drops health checks for the processors it wraps. It decides before the
/// event is built, but the sink still builds it for the metric processor.
struct DropHealthChecks(Vec<Arc<dyn EventProcessor>>);

impl EventProcessor for DropHealthChecks {
    fn is_interested(&self, description: &EventDescription) -> bool {
        description.name() != "health.check" && self.0.iter().any(|processor| processor.is_interested(description))
    }

    fn process(&self, event: &EventView<'_>) {
        let description = event.description();
        for processor in &self.0 {
            if processor.is_interested(&description) {
                processor.process(event);
            }
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        let failures: Vec<FlushError> = self.0.iter().filter_map(|processor| processor.flush().err()).collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(FlushError::new("drop health checks", SinkFlushError::from_failures(failures)))
        }
    }
}

fn main() {
    // One sampler decides for both log processors.
    let logs: Vec<Arc<dyn EventProcessor>> = vec![
        Arc::new(PrintingProcessor::log("console log")),
        Arc::new(PrintingProcessor::log("file log")),
    ];
    let sink = Sink::builder("service")
        .processors(vec![
            Arc::new(DropHealthChecks(logs)) as Arc<dyn EventProcessor>,
            Arc::new(PrintingProcessor::metric("metric")),
        ])
        .build();

    let route = String::from("/users");
    emit!(
        sink,
        RequestCompleted {
            route: Sensitive::new(route.as_str(), PUBLIC_DATA),
            duration_ms: 12.5,
        }
    );
    emit!(sink, HealthCheck);
}
