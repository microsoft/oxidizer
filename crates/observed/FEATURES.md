# observed - Key Features

## Event Definition

- **Typed events** - the `#[event("...")]` attribute macro turns a struct into a compile-time validated telemetry event
- **Per-signal attributes** - struct-level `#[event("...")]` declares the canonical event name; an optional severity attribute (`#[info]`, `#[warning]`, `#[error]`, `#[debug]`, `#[trace]`, `#[fatal]`) opts the event into a log signal, and one or more struct-level instrument attributes (`#[counter]`, `#[updown_counter]`, `#[gauge]`, `#[histogram]`) opt it into metrics (both are optional - a signal-less event carries only its name, fields, and enrichment); log/metric names default to the event name; `#[event("...", disabled)]` marks the event as opt-in only, a hint processors act on rather than a sink-enforced block
- **Event-level metric declaration** - a struct-level `#[<kind>(...)]` attribute declares an instrument, where `<kind>` is `counter`, `updown_counter`, `gauge`, or `histogram`; a bare `#[counter]` may be fieldless and records `1` per emission, while `#[updown_counter(field)]`, `#[gauge(field)]`, and `#[histogram(field)]` take a leading positional field naming the struct field supplying the metric value
- **Per-field routing** - default is log-only; `#[dimension(metric)]` (own-name key) or `#[dimension(metric = "...")]` (explicit key) marks a field as a metric dimension; the instrument's leading positional field names the field whose value becomes the metric value; `#[dimension(log = exclude)]` opts a field out of log routing; `#[dimension(log = "...")]` renames the log key; a bare `#[dimension]` is the explicit log-only default
- **Optional-field placeholders** - `Option` fields emit `"n/a"` when `None` by default; `#[if_none("...")]` sets a custom placeholder and `#[if_none(drop)]` omits the field entirely when `None`
- **Value-type enforcement** - a metric value field must be `#[unredacted]` (a classified value is rendered as a string, which carries no measurement) and a numeric primitive `Value` can carry (`u128`/`i128` are unsupported); `#[counter(x)]` additionally requires an unsigned integer and `#[updown_counter(x)]` a signed one, while `gauge`/`histogram` accept any supported numeric type including floats; a metric value field may never be an `Option<T>` (record optional data as a dimension instead); every mismatch is a compile-time error
- **Field redaction** - `#[unredacted]` bypasses redaction; `#[data_class(<expr>)]` wraps the value in `Sensitive` for classification
- **Lazy event construction** - `emit!` only constructs the event if at least one processor is interested
- **Source location** - automatic `code.file.path` and `code.line.number` on every record

## Context & Enrichment

- **Explicit sink passing** - `emit!(sink, event)` takes an `&Sink` as first argument; no ambient event or enrichment state that spans sinks
- **Scoped enrichment** - `.enrich(&sink, entries)` on closures/futures attaches untargeted key-value context to events emitted through that sink's scope
- **Per-sink thread-local storage** - each thread keeps one enrichment chain head per `Sink` it uses, in a thread-local vector at
  an index that each sink gets when it is built; enrichments are pushed onto the chain with RAII guards; the heads drop with their
  thread, so a later thread never inherits them, and a thread-local destructor can still enrich and emit while its thread exits
- **Typed enrichment structs** - `#[derive(Enrichment)]` converts structs into enrichment entries with the same field-level
  attributes as `Event` (`#[dimension(...)]`, `#[if_none(...)]`, `#[data_class]`, `#[unredacted]`);
  enrichment can opt into metric dimensions via `#[dimension(metric = "...")]` but cannot define a metric instrument
- **Per-sink enrichment** - `.enrich_for(&sink, target, entries)` targets context to a specific sink
- **Enrichment isolation** - library sinks can ignore untargeted enrichments via `SinkBuilder::isolated_enrichment()`
- **Cross-thread context transfer** - `sink.transfer_context()` captures enrichment state for cross-thread propagation

## Sink Lifecycle

- **Builder construction** - `Sink::builder(ID).build()` constructs a sink. Optional settings: `processors(...)`, `clock(...)`, and `event_sampler(...)`, each callable once, and `isolated_enrichment()`. The clock stamps every event's timestamp; it accepts a `tick::SimpleClock`, or a `tick::Clock` by value or by reference, and defaults to `SimpleClock::new_system()`
- **O(1) clone** - `Sink` cloning is cheap
- **Composite sinks** - `Sink::composite([a, b, …])` returns a sink that dispatches every event through each child in turn; each leaf must appear exactly once, and a duplicate - listed twice or reached through overlapping nested composites - panics
- **Noop sink** - `Sink::noop()` creates a sink with no processors for testing

## Emission & Routing

- **Independent interest query** - `Sink::is_interested` checks processor interest from an event description without sampling or constructing an event; emission makes its own decisions

- **Processor-based dispatch** - `emit!(sink, ...)` sends to the sink's interested processors via `EventProcessor::process`
- **Per-Sink event sampling** - `SinkBuilder::event_sampler` attaches a synchronous keep-or-drop decision that runs before that Sink's processors are asked; the sampler is fixed once the sink is built, and each sink in a composite decides with its own sampler; see `EventSampler::sample` for the invocation contract
- **Lazy event views** - each processor receives an `EventView` and pulls only the fields it needs; skipped getters do not evaluate, convert, or redact their values, but field enumeration and visitor work still occur. Laziness past construction is per field, not per signal - see `emit!`'s "What emitting costs"
- **Allocation-free static keys** - all field, enrichment, and interop keys are `&'static str`, so `Key`/`FieldDescriptor`/`LogFieldEntry`/`MetricFieldEntry` are `Copy` and snapshotting consumers (e.g. snapshotting/replay processors) retain keys with zero allocation. The `tracing` bridge forwards `tracing`'s `&'static` field/target/file names directly instead of cloning them.
- **Interest-based lazy construction** - processors implement the required `is_interested(&EventDescription)`, asked at most once per emission for each Sink; if every processor returns `false`, the event closure is never called
- **Per-type interest** - a processor that declares `EventProcessor::answers_interest` can answer `EventProcessor::interest` with `Never` or `Always` for an event type; each Sink remembers these answers per event type in one table that all threads share without locks or thread-local storage, skips `Never` processors, delivers to `Always` processors without asking, and drops an event that no processor can want after one lookup; a processor whose answers can change invalidates them through its `InterestGeneration`, and a Sink whose processors do not answer does no lookup at all
- **Per-processor filtering** - a processor that answers `false` from `is_interested` never receives the event, even when a peer accepted it
- **OpenTelemetry integration** - built on `opentelemetry_sdk` log and metric providers (value-layer only; no OTel Context dependency)
- **Foreign event interoperability** - the `interop` module exposes the type-erased `DynEvent` trait and `emit_dyn_event` entry point for bridging events from other telemetry crates (e.g. `tracing`, `log`) that cannot implement the typed `Event` trait. These adapted events flow through the sink's normal pipeline (enrichment, interest checks, processors). `interop` types are **not** re-exported at the crate root; reach them via `observed::interop::{DynEvent, emit_dyn_event}`.

## Privacy

- **Three-path field classification** - every field follows one of three redaction paths:
  1. **Default** - the type must implement `RedactedDisplay` (e.g. via `#[classified(...)]`). Compilation fails if it doesn't.
  2. **`data_class = <expr>`** - wraps the value in `Sensitive::new(value, expr)` before redaction, for types without built-in classification.
  3. **`unredacted`** - bypasses redaction entirely; the type must implement `Into<Value>`.
- **Redaction** - `Sensitive<T>` + `RedactionEngine` apply classification-aware redaction; explicit `#[unredacted]`, unclassified enrichment, and dynamic adaptor values bypass it and are caller-controlled
- **Per-processor redaction** - each processor owns its own `RedactionEngine` privately, passing it to getter closures during `visit_fields`/`visit_enrichments`; the getters accept any `&dyn Redactor`

```text
emit!(sink, MyEvent { a: expensive() })
-> sink.emit::<MyEvent, _>(|| MyEvent { a: expensive() }, source_location)
  │
  ├── noop check: if sink.is_noop() -> early exit (no processors)
  │
  ├── remembered interest: the EventProcessor::interest answers that the sink remembers for this thread and MyEvent
  │     -> if no processor can want it, early exit (event closure NOT called)
  │
  ├── sampler check: an attached EventSampler returns Continue or Drop
  │     -> if Drop, early exit (event closure NOT called)
  │
  ├── interest check: Always processors, plus Sometimes processors interested in MyEvent::DESCRIPTION
  │     -> if none interested, early exit (event closure NOT called)
  │
  ├── construct event: let event = closure()
  │
  ├── resolve enrichments: walk per-sink TLS linked list
  │
  ├── build EventView(event, enrichments) - cheap snapshot of event and enrichment state
  │
  └── for each interested processor:
        └── processor.process(&event_view)
              │
              ├─ LogEventProcessor (destination crate)
              │    event_view.visit_fields(|desc, getter| {
              │      if desc.log().is_some() { getter(&engine) }
              │    })
              │    -> SdkLoggerProvider -> Logger -> LogRecord
              │      -> LogProcessor (installed by LogDestination)
              │        ├─ SimpleLogProcessor -> StdoutLogExporter -> stdout
              │        ├─ BatchLogProcessor  -> WriteExporter   -> file (background thread)
              │        └─ (ETW, memory, …)
              │
              └─ MetricEventProcessor (destination crate)
                   event_view.visit_fields(|desc, getter| {
                     if let Some(metric) = desc.metric() {
                       if metric.instrument_description().is_some() {
                         // field metric value: record observed_utils::metric_number_of(&getter(&engine))
                       } else {
                         // metric dimension: getter(&engine) -> KeyValue
                       }
                     }
                   })
                   // event-level metric from description.metric() records 1.0
                   -> SdkMeterProvider -> Meter -> instruments
                     -> MetricReader (installed by MetricDestination)
                       ├─ PeriodicExporter -> StdoutMetricExporter -> stdout
                       └─ (ETW, memory, …)
```
