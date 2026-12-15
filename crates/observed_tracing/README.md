<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Observed Tracing Logo" width="96">

# Observed Tracing

[![crate.io](https://img.shields.io/crates/v/observed_tracing.svg)](https://crates.io/crates/observed_tracing)
[![docs.rs](https://docs.rs/observed_tracing/badge.svg)](https://docs.rs/observed_tracing)
[![MSRV](https://img.shields.io/crates/msrv/observed_tracing)](https://crates.io/crates/observed_tracing)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Tracing bridge - redirects `tracing` log output through emit pipelines.

[`EnrichedTracingBridge`][__link0] converts `tracing` events to
[`DynEvent`][__link1] instances and dispatches them
through [`emit_dyn_event`][__link2]. This means
tracing events carry the same enrichment context as `emit!()` events
(e.g. `request.id`, `tenant`) and route through the same sink pipelines.

## Recommended: a complete subscriber

When observed is the only tracing consumer, use
[`build_subscriber`][__link3]. It rejects
unwanted events before evaluating caller field expressions, avoiding their
computation as well as the bridge’s recording, formatting and dispatch.

```rust
use observed_tracing::EnrichedTracingBridge;

let subscriber = EnrichedTracingBridge::new(&sink).build_subscriber();
tracing::subscriber::with_default(subscriber, || {
    tracing::info!(request_id = 42, "request received");
});
```

This is dynamic filtering, not zero-cost logging or a cached static level
filter. Each emission still checks the optional custom metadata predicate
and the sink’s current interest. Accepted events pay for this admission in
addition to the normal downstream routing checks in observed.
[`Sink::is_interested`][__link4] aggregates its
processors’ interest in the event description without constructing fields.
This independent probe does not sample the event or reserve recipients.
Normal emission makes its own sampling and interest decisions.

## Advanced: independent consumers

Use [`build`][__link5] when composing independent
consumers on a [`tracing_subscriber::registry()`][__link6]-compatible subscriber.
Rejection then skips only this bridge’s recording, formatting and dispatch;
caller field expressions can still execute, even if every layer rejects the
event. Other layers can receive events this bridge rejects.

The complete subscriber does not expose span lookup for composing span-aware
layers. Any compatible layers added to it remain subject to its
observed-based global gate; adding a layer does **not** make admission
independent. Choose the layered API for consumer composition.

## Context and initialization

Interest is rechecked for each emission so processor initialization and
changing predicates take effect without rebuilding the subscriber.
Spans remain enabled independently of event interest; the bridge does not
export spans or turn their fields into enrichment.

## Privacy

The bridge exports tracing messages and field values without redaction.
Tracing values carry no data class, so the redaction engine of a processor
does not change them. This also applies to values that a message
interpolates, such as `tracing::info!("token={token}")`.

Treat each tracing event that reaches the bridge as trusted input. Do not
put secrets or personal data into these events. To export such data, emit
an observed event and classify the sensitive fields.

## Known upstream bug

A bug in `tracing-core` can cause a deadlock when a
[scoped][__link7] subscriber of this bridge holds
the last [`Sink`][__link8] clone and is dropped. This requires a
processor destructor that emits a tracing event, as OpenTelemetry SDK
providers do with the default `internal-logs` feature of
`opentelemetry_sdk`. A thread then waits forever, other threads can block in
`tracing`, and the process can fail to exit. See tracing issues
[\#3269][__link9] and
[\#3644][__link10].


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_tracing">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQb1P-elmnx_q8bd1fZD0DUvvob-9iF5GDVo5YbLFyG9mU7eAVhZIOCaG9ic2VydmVkZjAuMzIuMIJwb2JzZXJ2ZWRfdHJhY2luZ2UwLjEuMIJndHJhY2luZ2YwLjEuNDQ
 [__link0]: https://docs.rs/observed_tracing/0.1.0/observed_tracing/?search=EnrichedTracingBridge
 [__link1]: https://docs.rs/observed/0.32.0/observed/?search=interop::DynEvent
 [__link10]: https://github.com/tokio-rs/tracing/issues/3644
 [__link2]: https://docs.rs/observed/0.32.0/observed/?search=interop::emit_dyn_event
 [__link3]: https://docs.rs/observed_tracing/0.1.0/observed_tracing/?search=EnrichedTracingBridge::build_subscriber
 [__link4]: https://docs.rs/observed/0.32.0/observed/?search=Sink::is_interested
 [__link5]: https://docs.rs/observed_tracing/0.1.0/observed_tracing/?search=EnrichedTracingBridge::build
 [__link6]: `tracing_subscriber::registry()`
 [__link7]: https://docs.rs/tracing/0.1.44/tracing/?search=subscriber::set_default
 [__link8]: https://docs.rs/observed/0.32.0/observed/?search=Sink
 [__link9]: https://github.com/tokio-rs/tracing/issues/3269
