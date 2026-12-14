# Changelog

## [0.8.0] - 2026-12-09

- Breaking: Generate `ThreadPool::new().async_workers(...)` runtime setup for `arty` `0.8.0`.
- Support omitting the `arty::task::Context` parameter in `#[arty::main]` and `#[arty::test]`.
- Update the local requirement for `arty_macros_impl` from `=0.7.0` to `=0.8.0`.

## [0.7.0] - 2026-11-24

- Update entry-point expansion for runtime policies and panic hooks.
- Document automatic monitoring for application and test entry points.
- Update the local requirement for `arty_macros_impl` from `=0.6.1` to `=0.7.0`.
- Align the version with the `arty` package group at `0.7.0`.

## [0.6.1] - 2026-11-06

- Match the version of the `arty` package group. The macro source and
  expansion do not change.
- Require local package `arty_macros_impl` version `0.6.1` instead of `0.6.0`.

## [0.6.0] - 2026-11-02

- Breaking: Macro entry points use `arty::task::Context` instead of `Builtins`.
- Add the `panic = shutdown|ignore`, `monitor = enabled|disabled`, and
  `workers = all` configuration.
- Start one worker by default and use exact worker counts. The `#[arty::test]`
  macro disables monitoring unless the test uses `monitor = enabled`.
- Require local package `arty_macros_impl` version `=0.6.0` instead of `=0.5.0`.

## [0.5.0] - 2026-10-20

- Match the procedural macro package with the Arty 0.5 release.
- Require local package `arty_macros_impl` version `0.5.0` instead of `0.4.0`.
