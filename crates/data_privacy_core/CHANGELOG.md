# Changelog

## [0.1.5] - 2026-12-09

- Update test coverage and inherited `serde_json` dependency requirement.

## [0.1.4] - 2026-11-24

- Update mutation-test configuration without changing data-class behavior.

## [0.1.3] - 2026-10-20

- Refresh published documentation and optional-dependency test metadata; runtime behavior is unchanged.

## [0.1.2] - 2026-06-26

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.1.1] - 2026-06-11

- ✔️ Tasks

  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.1.0] - 2026-05-28

- ✨ Features

  - Initial release.
  - Core data classification types and traits extracted from `data_privacy`: `Classified`, `DataClass`, `IntoDataClass`, `RedactedDebug`, `RedactedDisplay`, `RedactedToString`, `Redactor`.
