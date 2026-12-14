# Changelog

## [0.2.6] - 2026-12-09

- Update test configuration and align with the `fakeable` version group at `0.2.6`.
- Update the local requirement for `fakeable_impl` from `=0.2.5` to `=0.2.6`.

## [0.2.5] - 2026-11-24

- Expand attribute, lifetime, wrapper-delegation, and mock-generation regression coverage.
- Update the local requirement for `fakeable_impl` from `=0.2.4` to `=0.2.5`.

## [0.2.4] - 2026-11-06

- Align the version with the `fakeable` package group. No independent source
  or macro expansion change.
- Update the local `fakeable_impl` requirement from `0.2.3` to `0.2.4`.

## [0.2.3] - 2026-11-02

- Update the exact implementation dependency for fixes to builds with different features. Accepted
  macro inputs and generated public items do not change.
- Update the requirement for local package `fakeable_impl` from `=0.2.2` to `=0.2.3`.

## [0.2.2] - 2026-10-20

- Published local dependency requirement(s) will move: fakeable_impl.
- Update local dependency requirements: fakeable_impl =0.2.1 -> 0.2.2.

## [0.2.1] - 2026-10-15

- Features

  - Add `fakes_feature = false` for unit-test-only fakes without a consumer Cargo feature ([#823](https://github.com/microsoft/oxidizer/pull/823)).
  - Support generated Mockall fakes for `pub(crate)` methods, preserving their visibility ([#823](https://github.com/microsoft/oxidizer/pull/823)).
  - Add `mockall_fake_visibility` to control generated mock container visibility without changing the public default ([#823](https://github.com/microsoft/oxidizer/pull/823)).

- Bug Fixes

  - Allow `clippy::unused_self` on generated real impls, including private helpers, while preserving explicit consumer lint attributes ([#823](https://github.com/microsoft/oxidizer/pull/823)).

- Dependencies

  - Require exactly `0.2.1` of `fakeable_impl`.
