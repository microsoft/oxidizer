# Event sampling design

This document gives the design decisions for event sampling in `observed_otel`.

Event sampling sends only some events to a destination. It decreases the
amount of telemetry. A sink sends each event to its processors. A destination
is a log or metric exporter. A pipeline is a group of destinations and
processors. A sampler decides if and when a pipeline gets an event.

## The sampler wraps a pipeline

`Builder::sampled` adds a sampler together with a pipeline. The pipeline gets
an event only if the sampler decides to send it. The other destinations and
processors of the sink get all events.

The `observed` crate had a sampler for the full sink. That sampler decided
for all processors of the sink. If it did not send an event, the metrics did
not count the event, and the counts were incorrect. With a pipeline, you can
sample the logs and send all events to the metrics.

Each call to `sampled` adds a different sampler. A pipeline can contain other
pipelines. The `sampled` function makes a pipeline that contains a sampler.

## One decision for each event

The sampler decides one time for each event. The decision applies to all
destinations and processors in its pipeline. Thus, the logs and the metrics
of a pipeline contain the same events. A metric destination in a pipeline
counts only the events that the sampler sends.

The sink calls `should_sample` only for an event that at least one
destination or processor in the pipeline wants. The sink calls the sampler on
the thread that emits the event. Thus, the current OpenTelemetry context is
the context of the event. A sampler can use this context to decide from the
trace of the event.

`should_sample` returns a `SamplingBatch`, which is a list of events to send.
With this list, one function is sufficient to send, drop, or hold an event:

- To send the event, the sampler returns a batch that contains the event.
- To drop the event, the sampler returns an empty batch.
- To hold the event, the sampler keeps a batch that contains the event. A later
  call returns this batch.

## The decision comes after the event is built

Before the sink builds an event, it asks each processor `is_interested`. If no
processor wants the event, the sink does not build it. After the build, the
sink calls `process` for each processor that wants the event.

The sampler decides in `process`, after the build. The sink calls `process`
one time for each event. Other code can call `Sink::is_interested` more times
for one event. For example, `http_telemetry` asks the sink before it emits.
Thus, a sampler that counts events or uses random numbers in `is_interested`
counts some events two times.

The destinations of a pipeline remove events before the build, for example
by severity. The sampler decides only for the events that the destinations
want.

This decision has overhead. A sampler cannot stop the build of an event. Thus,
the sink also builds the events that the sampler does not send. The benchmark
`observed_otel_event_sampling` measures the time that a sampler adds to each
event, and the time to hold an event.

## What a sampler reads

`EventSamplingContext` gives the event and the values of its fields and
enrichment entries by name. The values are not redacted. Thus, a sampler can
decide from the real values, for example from a status code or a tenant. Each
destination redacts the event after the decision, with its own redaction
policy.

If a sampler holds an event, the samplers in its pipeline read a copy of the
event. The values of this copy are redacted.

If more than one enrichment entry has the same key, `enrichment_value` gives
the innermost entry.

## How a sampler finds a value

`field_value` and `enrichment_value` examine the fields and the entries in
sequence until they find the name. Thus, the time of a lookup increases with
the number of fields and entries.

A lookup that does not depend on the number of fields needs a change in
`observed`. The `#[event]` macro can make a table of the field names when the
code compiles. This design does not include that change.

## Redaction and resource of a pipeline

A pipeline uses the redaction policy and the resource of the builder that
contains it. The pipeline can add its own redaction policy and resource. For
a data class or a resource key that both set, the pipeline uses its own
setting.

## Flush

`Sink::flush` calls the `flush` function of each sampler, and sends the events
that this function returns. Then it flushes all processors of the pipeline.
Thus, the processors flush these events also.

If the flush of one or more processors gives an error, the flush of the
pipeline gives one error. That error contains the errors of all these
processors.

By default, the `flush` function of a sampler returns no events. If a sampler
holds events, its `flush` function must return them. If a sampler still holds
events when the sink is dropped, these events are not sent. Thus, call
`Sink::flush` before you drop the sink.

## A sampler can hold an event

A sampler can hold an event and send it later. For example, it can hold debug
events and send them only when an error follows. The `LogSampler` of
`observed_otel` held log records. This design replaces `LogSampler` with the
event sampler.

The event exists only while the sink emits it. Thus, a held event is a copy.
`observed_otel` makes the copy after `should_sample` returns, and only if the
sampler kept the event. It does not copy an event that the sampler sends
immediately or drops.

The values of the copy are redacted. Thus, a sampler does not keep private
values in memory. Each destination can have its own redaction policy, so an
event can have more than one copy. Each destination gets the copy for its
policy. A processor that is not a destination gets the copy for the policy of
the pipeline.

A held event keeps its time and its OpenTelemetry context. Thus, its log has
the trace ID and the span ID of the code that emitted the event. The metrics
count the event when the sampler sends it.

The sampler must limit the number of events that it holds, because each copy
uses memory. `observed_otel` does not set a limit, because only the sampler
knows which events are important.

Only the sampler that held an event can return it, because the copies are for
the destinations of its pipeline. If a different sampler returns the event,
`observed_otel` panics.

## Rules for a sampler

A sampler must not log or export the values that it reads. A sampler must not
emit events to this sink or to a different sink. The sink calls the sampler
while it emits an event. While a thread emits an event, all sinks ignore the
other events that this thread emits. A flush does not have this protection.

A sampler must be `Send`, `Sync`, and `'static`. The sink can emit events from
many threads at the same time, and each thread calls the same sampler. A flush
can run at the same time also.

## Tests for a sampler

To test a sampler, add it to a sink with a memory destination from
`observed_destination_memory`. Then emit events and examine the log records
that the destination gets. The documentation of `EventSampler` shows an
example.

`observed_otel` does not give a way to make an `EventSamplingContext` in a
test. A context needs an `EventView`. `EventView::new_synthetic` makes a view
without enrichment entries, and an `#[event]` value has no public way to make
a view. A test through a sink includes the enrichment entries.
