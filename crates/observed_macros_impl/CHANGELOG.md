# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.32.0] - 2026-12-09

- Parse and validate `boundaries = <expr>` on `#[histogram(...)]` attributes.
- Update test naming, inherited procedural-macro dependency requirements, and align with the `observed` version group at `0.32.0`.

## [0.31.0] - 2026-11-24

- Implement flattened-field validation, nested metric detection, visitor generation, and early-stop propagation.
- Align the version with the `observed` package group at `0.31.0`.

## [0.30.1] - 2026-11-06

- Align the version with the `observed` package group. No independent source
  or macro expansion change.

## [0.30.0] - 2026-11-02

- Borrow metadata and store small collections inline to reduce allocations during macro expansion,
  which generates code from macro inputs.
- Accepted attributes and generated event and enrichment APIs and behavior do not change.
- Use version 0.30.0 to match the Observed packages.

## [0.29.0] - 2026-10-20

- Align the macro implementation with the Observed 0.29 release.
- Version alignment: group observed [observed, observed_macros, observed_macros_impl] aligns to 0.29.0.

## [0.26.0] - 2026-09-10

### Changed

- Align the macro implementation package with `observed 0.26.0`. This crate
  continues to implement `#[event(...)]` and `#[derive(Enrichment)]` behind the
  `observed_macros` entry points.

### Breaking

- `#[event(...)]` now rejects a field holding a mutable reference (`&mut T` or
  `Option<&mut T>`) while parsing. This also rejects previously valid inputs,
  including an `#[unredacted]` field of type `&mut u64`. Use a shared reference
  or an owned value instead ([#730](https://github.com/microsoft/oxidizer/pull/730)).
