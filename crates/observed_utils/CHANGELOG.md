# Changelog

## [0.8.0] - 2026-12-09

- Breaking: Public APIs expose types from `observed` (`0.32.0`) and `tick` (`0.11.0`).
- Update integration test naming and local dependency requirements.
- Update the local requirement for `data_privacy` from `^0.13.3` to `^0.13.4`.
- Update the local requirement for `observed` from `^0.31.0` to `^0.32.0`.

## [0.7.0] - 2026-11-24

- Breaking: Update event formatting utilities for the new Observed field-visitation and timing contracts.
- Update the local requirement for `data_privacy` from `^0.13.2` to `^0.13.3`.
- Update the local requirement for `observed` from `^0.30.1` to `^0.31.0`.

## [0.6.1] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Update the local `observed` requirement from `0.30.0` to `0.30.1`.

## [0.6.0] - 2026-11-02

- Update dependencies to use Observed 0.30.0 and its public tick types. This release does not change
  the package's source code.
- Update the requirement for local package `data_privacy` from `0.13.1` to `0.13.2`.
- Update the requirement for local package `observed` from `0.29.0` to `0.30.0`.

## [0.5.0] - 2026-10-20

- The public API exposes types from `observed`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: data_privacy ^0.13.0 -> 0.13.1; observed ^0.28.0 -> 0.29.0.

## [0.4.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.27.0` of `observed`

- ✔️ Tasks

  - bump OpenTelemetry crates to 0.33.0 ([#784](https://github.com/microsoft/oxidizer/pull/784))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.0] - 2026-09-10

### Breaking

- Now requires `0.13.0` of `data_privacy`
- Now requires `0.26.0` of `observed`

## [0.2.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.25.0` of `observed`

## [0.1.0] - 2026-08-25

### Added

- Initial release of `observed_utils`, the optional companion to `observed`
  for consumers that export to OpenTelemetry.
- `any_value_of`, `otel_value_of` and `otel_severity_of` convert an `observed`
  `Value` or `Severity` into its OpenTelemetry counterpart. `observed` itself no
  longer depends on `opentelemetry`, so an exporter needs this conversion and
  should call it rather than copy it.
- `metric_number_of` extracts the `f64` a metric instrument records from a
  `Value`, or `None` when the value is not numeric.
- `format_any_value` renders an OpenTelemetry `AnyValue` in human-readable form
  instead of its noisy `Debug` shape.
- `SensitiveSlice`, a type-erased, heap-allocation-free collection of
  `RedactedDisplay` references that renders at most `N` items.
