// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Event sampling with `observed_otel::Builder::sampled`.
//!
//! Three sinks show three kinds of samplers:
//!
//! - A probabilistic sampler sends every warning and error, and 10% of the
//!   other events.
//! - A property-based sampler reads the `status` field and sends only the
//!   requests that failed with a server error.
//! - A trace-based sampler sends only the events of sampled traces.
//!
//! Run with:
//! ```sh
//! cargo run -p observed_otel --example observed_event_sampling
//! ```

use observed::{Severity, Value, emit, event};
use observed_destination_stdout::stdout_logs;
use observed_otel::log;
use observed_otel::sampling::{EventSampler, EventSamplingContext};
use opentelemetry::Context;
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState};

#[event("request.completed")]
#[info("Request completed")]
struct RequestCompleted {
    #[unredacted]
    status: i64,
}

#[event("request.failed")]
#[error("Request failed")]
struct RequestFailed;

/// Sends every warning and error, and 10% of the other events.
struct TenPercentBelowWarning;

impl EventSampler for TenPercentBelowWarning {
    fn should_sample(&self, context: &EventSamplingContext<'_>) -> bool {
        match context.event().severity() {
            Some(severity) if severity >= Severity::Warn => true,
            _ => fastrand::f64() < 0.1,
        }
    }
}

/// Sends only the requests that failed with a server error.
struct ServerErrorsOnly;

impl EventSampler for ServerErrorsOnly {
    fn should_sample(&self, context: &EventSamplingContext<'_>) -> bool {
        matches!(context.field_value("status"), Some(Value::I64(status)) if status >= 500)
    }
}

/// Sends only the events of sampled traces.
struct SampledTracesOnly;

impl EventSampler for SampledTracesOnly {
    fn should_sample(&self, _context: &EventSamplingContext<'_>) -> bool {
        // The sampler runs on the thread that emits the event, so the current
        // OpenTelemetry context is the context of the event.
        Context::current().span().span_context().is_sampled()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    println!("Probabilistic: every warning and error, and 10% of the other events");
    let sink = observed_otel::builder()
        .sampled(TenPercentBelowWarning, log(stdout_logs()))
        .build()?;
    for _ in 0..20 {
        emit!(sink, RequestCompleted { status: 200 });
    }
    emit!(sink, RequestFailed);
    sink.flush()?;

    println!("Property-based: only the requests that failed with a server error");
    let sink = observed_otel::builder().sampled(ServerErrorsOnly, log(stdout_logs())).build()?;
    emit!(sink, RequestCompleted { status: 200 });
    emit!(sink, RequestCompleted { status: 503 });
    sink.flush()?;

    println!("Trace-based: only the events of sampled traces");
    let sink = observed_otel::builder().sampled(SampledTracesOnly, log(stdout_logs())).build()?;
    for (trace, flags) in [(1, TraceFlags::SAMPLED), (2, TraceFlags::NOT_SAMPLED)] {
        let span_context = SpanContext::new(TraceId::from(trace), SpanId::from(1), flags, true, TraceState::default());
        let _attached = Context::current().with_remote_span_context(span_context).attach();
        emit!(sink, RequestCompleted { status: 200 });
    }
    sink.flush()?;
    Ok(())
}
