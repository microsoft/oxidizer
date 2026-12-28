# Changelog

## [0.1.5] - 2026-12-09

- Clarify `NumaNode` documentation and declare required features on integration test targets.

## [0.1.4] - 2026-11-24

- Clarify coordinate, relocation, reference, and no_std support boundaries.
- Expand owner-identity exhaustion regression coverage.

## [0.1.3] - 2026-11-02

- Implement `ThreadAware` for `SocketAddr`, `SocketAddrV4`, and `SocketAddrV6` when `std` is
  enabled.

## [0.1.2] - 2026-10-20

- Move documentation-only modules to their stable names. Clarify the relocation contracts.

## [0.1.1] - 2026-09-10

### Added

- Implement `ThreadAware` for `&'static str` ([#721](https://github.com/microsoft/oxidizer/pull/721)).

### Fixed

- Prevent runtime owner identities from wrapping and being reused. Clarify the relocation and
  coordinate lifetime guarantees. These changes are compatible with `0.1.0`. The breaking
  workspace adoption affects `thread_aware` and its consumers, not this core crate
  ([#721](https://github.com/microsoft/oxidizer/pull/721)).
