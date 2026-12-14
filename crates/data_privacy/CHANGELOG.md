# Changelog

## [0.13.4] - 2026-12-09

- Declare required features on integration test targets and update inherited workspace dependency requirements.
- Update the local requirement for `data_privacy_core` from `^0.1.4` to `^0.1.5`.
- Update the local requirement for `data_privacy_macros` from `=0.13.3` to `=0.13.4`.

## [0.13.3] - 2026-11-24

- Expand redaction-engine and sensitive-value formatting regression coverage.
- Update the local requirement for `data_privacy_core` from `^0.1.3` to `^0.1.4`.
- Update the local requirement for `data_privacy_macros` from `=0.13.2` to `=0.13.3`.

## [0.13.2] - 2026-11-02

- Clarify that xxH3 hashes let applications match related values but do not protect the original
  data. Hashing behavior and public APIs do not change.
- Update the requirement for local package `data_privacy_macros` from `=0.13.1` to `=0.13.2`.

## [0.13.1] - 2026-10-20

- Refresh published documentation and package metadata for the current macro family.
- Update local dependency requirements: data_privacy_core ^0.1.2 -> 0.1.3; data_privacy_macros =0.13.0 -> 0.13.1.

## [0.13.0] - 2026-09-10

### Changed

- Align `data_privacy`, `data_privacy_macros`, and `data_privacy_macros_impl`
  on the `0.13.0` release line. `data_privacy_core` remains at `0.1.2`.

### Maintenance

- Now requires `0.13.0` of `data_privacy_macros`

### Bug Fixes

- declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

## [0.12.4] - 2026-07-24

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

- 🔄 Continuous Integration

  - add cargo-machete for workspace-wide unused-dependency detection ([#578](https://github.com/microsoft/oxidizer/pull/578))

## [0.12.3] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.1.2` of `data_privacy_core`
  - Now requires `0.10.3` of `data_privacy_macros`

- ✨ Features

  - enable and enforce unreachable_pub lint ([#493](https://github.com/microsoft/oxidizer/pull/493))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))
  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.12.2] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`

- ✔️ Tasks

  - bump MSRV to 1.93 and adopt new stdlib helpers ([#474](https://github.com/microsoft/oxidizer/pull/474))

## [0.12.1] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.10.1` of `data_privacy_macros_impl`

- 📚 Documentation

  - document derive macros ([#486](https://github.com/microsoft/oxidizer/pull/486))

## [0.12.0] - 2026-06-03

- ✨ Features

  - Introduce the `Redactor` trait as the primary interface for redaction, replacing direct use of `RedactionEngine` in trait signatures.
  - `RedactionEngine` now implements the `Redactor` trait.
  - `RedactedDebug::fmt` and `RedactedDisplay::fmt` now accept `&dyn Redactor` instead of `&RedactionEngine`.
  - `RedactedToString::to_redacted_string` now accepts `&dyn Redactor` instead of `&RedactionEngine`.
  - Rename `would_redact` into `redacts` and implement it for all redactors.
  - Move core types and traits (`Classified`, `DataClass`, `IntoDataClass`, `RedactedDebug`, `RedactedDisplay`, `RedactedToString`, `Redactor`) to the new `data_privacy_core` crate, re-exported from `data_privacy`.

## [0.11.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.9.2` of `data_privacy_macros`
  - Now requires `0.9.2` of `data_privacy_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.11.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.9.1` of `data_privacy_macros`
  - Now requires `0.9.1` of `data_privacy_macros_impl`

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))

## [0.11.0] - 2026-03-20

- ✨ Features

  - Support redaction suppression.
  - Add named-field struct support and trait bounds in #[classified] ([#261](https://github.com/microsoft/oxidizer/pull/261))

## [0.10.1] - 2026-01-14

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))

- ✔️ Tasks

  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))

- 🔄 Continuous Integration

  - Add spell checker ([#158](https://github.com/microsoft/oxidizer/pull/158))

## [0.10.0] - 2025-12-17

- ✨ Features

  - Better serialization and perf. ([#133](https://github.com/microsoft/oxidizer/pull/133))

- 🐛 Bug Fixes

  - Strip links in readme.md generation because cargo-rdme has problems with link comprehension ([#146](https://github.com/microsoft/oxidizer/pull/146))

## [0.9.0] - 2025-12-16

- 🧩 Miscellaneous

  - Make it to_redacted_string to avoid annoying downstream conflicts. ([#143](https://github.com/microsoft/oxidizer/pull/143))

## [0.8.0] - 2025-12-10

- ✨ Features

  - Add a redactor that uses RapidHash ([#114](https://github.com/microsoft/oxidizer/pull/114))

- 🔄 Continuous Integration

  - Linting for Cargo.toml files ([#110](https://github.com/microsoft/oxidizer/pull/110))
  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))

## [0.7.0] - 2025-12-05

- ✨ Features

  - Improve data_privacy UX ([#89](https://github.com/microsoft/oxidizer/pull/89))

- ✔️ Tasks

  - Enable the missing_docs compiler lint. ([#102](https://github.com/microsoft/oxidizer/pull/102))
  - enable docs.rs documentation for feature-gated code ([#99](https://github.com/microsoft/oxidizer/pull/99))

## [0.6.0] - 2025-11-27

- ✨ Features

  - Major improvements in the data_privacy crate ([#50](https://github.com/microsoft/oxidizer/pull/50))
  - Introduce the #[classified] macro ([#48](https://github.com/microsoft/oxidizer/pull/48))
  - Add fundle ([#39](https://github.com/microsoft/oxidizer/pull/39))

- 📚 Documentation

  - A few doc-related fixes ([#80](https://github.com/microsoft/oxidizer/pull/80))
  - Add logos and favicons to our crate docs ([#44](https://github.com/microsoft/oxidizer/pull/44))

- ✔️ Tasks

  - Enable unwrap_used and panic clippy lints ([#67](https://github.com/microsoft/oxidizer/pull/67))

## [0.5.0] - 2025-10-06

- 🐛 Bug Fixes

  - Fix buffer handling optimization as per issue #36 ([#37](https://github.com/microsoft/oxidizer/pull/37))

- ✔️ Tasks

  - A few fixes ([#22](https://github.com/microsoft/oxidizer/pull/22))
  - Add add-crate.ps1 which initializes a new crate folder in the repo ([#19](https://github.com/microsoft/oxidizer/pull/19))
  - Get CHANGELOG and version bump handling under control ([#17](https://github.com/microsoft/oxidizer/pull/17))

- 🔄 Continuous Integration

  - Add support for 'cargo check-external-types' ([#35](https://github.com/microsoft/oxidizer/pull/35))

## [0.4.0] - 2025-09-22

- ✨ Features

  - Make RedactionEngine clonable. ([#13](https://github.com/microsoft/oxidizer/pull/13))

- 📚 Documentation

  - Add some panache to the repo ([#14](https://github.com/microsoft/oxidizer/pull/14))

## [0.3.0] - 2025-09-15

- 🧩 Miscellaneous

  - Fixes to enable producing a proper crates.io version ([#11](https://github.com/microsoft/oxidizer/pull/11))
  - Organize changelogs ([#8](https://github.com/microsoft/oxidizer/pull/8))

## [0.2.11] - 2025-09-12

- 🧩 Miscellaneous

  - Bump data_privacy
  - One more bump
  - Bump privacy macros

## [0.2.9] - 2025-09-11

- ✔️ Tasks

  - Release
  - Release

- 🧩 Miscellaneous

  - Bump version for packages: -p data_privacy_macros -p data_privacy
  - One more bump
  - Another bump
  - Another bump
  - Bump another time
  - One more version bump
  - Bump to alpha version
  - Another version bump
  - More version changes
  - Version changes
  - Improve code coverage ([#6](https://github.com/microsoft/oxidizer/pull/6))
  - Few automation/CI improvements ([#5](https://github.com/microsoft/oxidizer/pull/5))

## [0.1.0] - 2025-08-22

- 🧩 Miscellaneous

  - Finish repo setup and checkin data_privacy crate ([#4](https://github.com/microsoft/oxidizer/pull/4))
