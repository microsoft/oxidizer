# Changelog

## [0.8.0] - 2026-12-09

- Breaking: Emit `ThreadPool`-based builder calls targeting `arty` `0.8.0`.
- Support argumentless async entry points for `#[arty::main]` and `#[arty::test]`.
- Update inherited procedural-macro dependency requirements.

## [0.7.0] - 2026-11-24

- Generate new runtime policy and hook calls for Arty entry points.
- Align the version with the `arty` package group at `0.7.0`.

## [0.6.1] - 2026-11-06

- Simplify macro documentation and the package description. Accepted invocations and
  generated entry points do not change.

## [0.6.0] - 2026-11-02

- Breaking: Generate entry points that use `arty::task::Context` and the Arty 0.6.0 runtime
  configuration.
- Accept panic and monitor policies, exact worker counts, and `workers = all`. Tests that use the
  runtime disable monitoring by default.
- Use version 0.6.0 to match the other Arty packages.

## [0.5.0] - 2026-10-20

- Align the macro implementation with Arty 0.5 and retain renamed-dependency resolution support.
