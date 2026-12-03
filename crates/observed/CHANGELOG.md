# Changelog

## [0.32.0] - 2026-12-02

- Breaking: Enable instrumentation on Performables 0.6 and configure the matching Seismograph 0.7 recorder. The previous Performables 0.5 feature settings no longer enable internal ownership events.
- Add optional histogram bucket boundaries to `MetricDescription` and the `event` macro.
- Reject non-finite or unordered explicit boundaries. Existing descriptions without boundaries keep their previous behavior.
- Align the version with the `observed` package family.
- Update the local requirement for `observed_macros` from `=0.31.0` to `=0.32.0`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies.

## [0.31.0] - 2026-11-24

- Breaking: Split field visitation into VisitFields and require it for Event implementations.
- Add #[flatten] fields with nested field routing, redaction, metrics, and visitor short-circuiting.
- Remove the forwarding `seismograph` feature. Enable instrumentation directly on Performables when needed.
- Update the local requirement for `data_privacy` from `^0.13.2` to `^0.13.3`.
- Update the local requirement for `observed_macros` from `=0.30.1` to `=0.31.0`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.30.1] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Keep the `observed` macro companions at the same version.
- Update the local `observed_macros` requirement from `0.30.0` to `0.30.1`.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.30.0] - 2026-11-02

- Reuse enrichment nodes, which hold extra event context, and storage used to restore that context
  across future polls. This reduces allocations.
- Reduce the work needed to process sinks and enrichment. Event routing, enrichment behavior, and
  accepted macro inputs do not change.
- Update the public tick dependency. Use version 0.30.0 for all Observed packages.
- Update the requirement for local package `data_privacy` from `0.13.1` to `0.13.2`.
- Update the requirement for local package `observed_macros` from `=0.29.0` to `=0.30.0`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.29.0] - 2026-10-20

- The public API exposes types from `tick`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: data_privacy ^0.13.0 -> 0.13.1; observed_macros =0.28.0 -> 0.29.0; ohno ^0.5.2 -> 0.5.3; performables ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1; tick ^0.7.1 -> 0.8.0.

## [Unreleased]

### Added

- `EventSamplingContext::processors_interested`.

### Changed

- A Sink calls its event sampler before `EventProcessor::is_interested`.
- `EventProcessor::is_interested` runs at most once per emission per Sink.
- A Sink holds at most 64 processors, counting every leaf of a composite
  together. `SinkBuilder::build` and `Sink::composite` panic past that.
- `EventSamplingContext` is no longer `Sync` or `RefUnwindSafe`.

### Removed

- `EventSamplingContext::sink_id`.
- `EventSamplingContext::timestamp`.
- The public `EventSamplingContext::new`.

## [0.27.0] - 2026-10-05

### Changed

- `Sink::with_event_sampler` takes `impl Into<Box<dyn EventSampler>>`
  instead of `Arc<dyn EventSampler>`, so it accepts the sampler itself or a
  `Box<dyn EventSampler>`, for example a sampler chosen at runtime. Pass the
  sampler itself: `with_event_sampler(MySampler)` instead of
  `with_event_sampler(Arc::new(MySampler))`. To share state between Sinks,
  keep it behind an `Arc` in the sampler and attach a clone to each Sink.

- 🔧 Maintenance

  - Now requires `0.2.0` of `performables`
  - Now requires `0.7.1` of `tick`

- 🐛 Bug Fixes

  - give the observed and metabench `basic` examples unique names ([#773](https://github.com/microsoft/oxidizer/pull/773))

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.26.0] - 2026-09-10

### Added

- Initial release of Event sampling API through `EventSampler` and
  `Sink::with_event_sampler`. Each interested Sink calls its sampler once with
  a read-only `EventSamplingContext` which returns either
  `EventSamplingDecision::Continue` to continue normal event processing or
  `EventSamplingDecision::Drop` to discard the whole event for that Sink.

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.13.0` of `data_privacy`
- Now requires `0.26.0` of `observed_macros`
- Now requires `0.5.2` of `ohno`
- Now requires `0.12.0` of `thread_aware`
- Now requires `0.7.0` of `tick`

### Features

- add event sampling support ([#725](https://github.com/microsoft/oxidizer/pull/725))

### Bug Fixes

- correct enrichment and test-harness behavior ([#712](https://github.com/microsoft/oxidizer/pull/712))

### Performance

- benchmark emit paths with the production clock ([#724](https://github.com/microsoft/oxidizer/pull/724))

### Documentation

- add event sampling example ([#731](https://github.com/microsoft/oxidizer/pull/731))
- align documentation with the runtime contract ([#710](https://github.com/microsoft/oxidizer/pull/710))
- correct example and benchmark commentary ([#711](https://github.com/microsoft/oxidizer/pull/711))

## [0.25.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.5.0` of `ohno`
  - Now requires `0.11.0` of `thread_aware`
  - Now requires `0.6.0` of `tick`

- ✨ Features

  - introduce the observed_utils crate ([#677](https://github.com/microsoft/oxidizer/pull/677))

- ✔️ Tasks

  - bump all_the_time to 0.6.2 ([#690](https://github.com/microsoft/oxidizer/pull/690))

## [0.24.0] - 2026-08-17

### Added

- Initial release of `observed`, a structured telemetry framework with typed
  events, enrichment, redaction, and per-field routing to OpenTelemetry.
- `#[event(...)]` and the `emit!` macro for defining and emitting typed
  telemetry events.
- Scoped, stackable enrichment via `#[derive(Enrichment)]` and RAII guards, with
  cross-thread context propagation.
- Data-classification-aware redaction integrated with the `data_privacy` crate.
- `Value::U64` and `From` conversions for the remaining integer widths (`i8`,
  `i16`, `u8`, `u16`, `u64`, `usize`, `isize`), so an unredacted numeric field
  keeps its own type instead of being widened, saturated or stringified. `u64`
  gets its own variant because more than half its range does not fit in `i64`,
  and byte and request counters live exactly in that half. Exporters need a
  `U64` arm; `Value` is `#[non_exhaustive]`, so adding the variant is
  source-compatible for matchers outside the crate. `u128` and `i128` remain
  unsupported: no telemetry backend represents them.

### Changed

- A metric instrument's value field must now be `#[unredacted]` and a supported
  numeric primitive, checked by `#[event(...)]` at compile time. Previously a
  classified value field, a non-numeric `gauge`/`histogram` field, or a width
  `Value` could not carry was accepted and then silently recorded nothing (or
  failed deep inside the expansion with `Value: From<u64> is not satisfied`).
- The reentrancy guard is now acquired after the event value has been built, so
  telemetry emitted by a helper called from a field initializer is no longer
  dropped. The guard covers processor dispatch only.
- The guard returned by `Transfer::apply_current_thread` is now `!Send`, so it
  cannot be dropped on a thread other than the one that applied it.

### Fixed

- `Value::from_redacted` no longer exports a partial string when a
  `RedactedDisplay` implementation fails part-way through; the value is erased
  instead. The re-entrant path no longer uses `to_string`, which panics on such
  a failure.
- Fields written with raw identifiers are exported under their plain name, so
  `r#type` is recorded as `type` rather than `r#type`.
