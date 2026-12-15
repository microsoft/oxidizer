<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Observed Delayed Logo" width="96">

# Observed Delayed

[![crate.io](https://img.shields.io/crates/v/observed_delayed.svg)](https://crates.io/crates/observed_delayed)
[![docs.rs](https://docs.rs/observed_delayed/badge.svg)](https://docs.rs/observed_delayed)
[![MSRV](https://img.shields.io/crates/msrv/observed_delayed)](https://crates.io/crates/observed_delayed)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Delayed (deferred-initialization) event processor.

Useful for scenarios where the application needs to emit events before the
full configuration is loaded and the real processors are available.
The delayed processor buffers events in memory until it is initialized
with the real processors, at which point it drains the buffer and forwards
subsequent events directly.

[`DelayedEventProcessor::new`][__link0] returns a `(processor, sender)` pair.
The processor buffers events in memory until the sender’s
[`initialize`][__link1] is called, then drains
the buffer through the supplied inner processors and forwards every
subsequent event directly.

While the replay runs, events from other threads already reach the inner
processors, so they can arrive before older buffered events. Replayed events
keep their original timestamps.

Classified field values are redacted at capture time using the
[`data_privacy::RedactionEngine`][__link2] passed to
[`DelayedEventProcessor::new`][__link3]; on replay they are emitted as plain
unredacted values.

The buffer holds at most `capacity` events and drops the oldest events on overflow.

## Examples

The following example buffers startup events, then uses
`observed_otel::processor_builder` to initialize the delayed processor with
log and metric destinations.

```rust

fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // ...

    // Set up a Sink from observed crate with a delayed processor.
    // It will buffer events until the real processors are ready.
    let engine = RedactionEngine::builder().build();
    let (processor, init_sender) = DelayedEventProcessor::new(DEFAULT_BUFFER_CAPACITY, engine);
    let sink = Sink::builder(APP)
        .processors(vec![Arc::new(processor) as Arc<dyn EventProcessor>])
        .clock(tick::SimpleClock::new_system())
        .build();

    // Start emitting events; they will be buffered.
    emit!(sink, AppStarting);

    // Build the real processors from log and metric destinations.
    let processors = processor_builder()
        .resource(resource)
        .log(
            stdout_logs()
                .level(log_level)
                .format_config(LogFormatConfig::default()),
        )
        .metric(stdout_metrics())
        .build()?;

    // Use the init_sender to initialize the delayed processor with the real processors;
    // This replays the buffered events and forwards subsequent events to the real processors.
    let report = init_sender.initialize(processors);

    assert_eq!(report.replayed, 1);
    assert_eq!(report.dropped, 0);

    emit!(sink, AppStarting);
    sink.flush().unwrap();

    // ...
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_delayed">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbAMn8dt7nJZoba3FOullqBp0bbzBeVHwhOWcberGijZPe8vthZIKCbGRhdGFfcHJpdmFjeWYwLjEzLjSCcG9ic2VydmVkX2RlbGF5ZWRlMC4xLjA
 [__link0]: https://docs.rs/observed_delayed/0.1.0/observed_delayed/?search=DelayedEventProcessor::new
 [__link1]: https://docs.rs/observed_delayed/0.1.0/observed_delayed/?search=DelayedInitSender::initialize
 [__link2]: https://docs.rs/data_privacy/0.13.4/data_privacy/?search=RedactionEngine
 [__link3]: https://docs.rs/observed_delayed/0.1.0/observed_delayed/?search=DelayedEventProcessor::new
