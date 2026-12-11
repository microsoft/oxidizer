# Changelog

## [0.13.4] - 2026-12-09

- Update inherited `syn` requirement and align with the `data_privacy` version group at `0.13.4`.
- Update the local requirement for `data_privacy_macros_impl` from `=0.13.3` to `=0.13.4`.

## [0.13.3] - 2026-11-24

- Update the private privacy macro shim and compiler-error conversion.
- Update the local requirement for `data_privacy_macros_impl` from `=0.13.2` to `=0.13.3`.

## [0.13.2] - 2026-11-02

- Use version 0.13.2 to match the data_privacy packages. Macro behavior does not change.
- Update the requirement for local package `data_privacy_macros_impl` from `=0.13.1` to `=0.13.2`.

## [0.13.1] - 2026-10-20

- Refresh published macro documentation and align private implementation metadata.
- Update local dependency requirements: data_privacy_macros_impl =0.13.0 -> 0.13.1.

## [0.13.0] - 2026-09-10

### Maintenance

- Now requires `0.13.0` of `data_privacy_macros_impl`

## [0.10.3] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.10.3` of `data_privacy_macros_impl`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.10.2] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.10.2` of `data_privacy_macros_impl`

## [0.10.1] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.10.1` of `data_privacy_macros_impl`

## [0.10.0] - 2026-06-03

- ✨ Features

  - Generated code now uses `&dyn Redactor` instead of `&RedactionEngine` to match updated trait signatures in `data_privacy`.

## [0.9.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.9.2` of `data_privacy_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))
  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))

- 🔄 Continuous Integration

  - Add spell checker ([#158](https://github.com/microsoft/oxidizer/pull/158))

## [0.9.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.9.1` of `data_privacy_macros_impl`

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))
  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))

- 🔄 Continuous Integration

  - Add spell checker ([#158](https://github.com/microsoft/oxidizer/pull/158))

## [0.9.0] - 2025-12-16

- ✨ Features

  - Better serialization and perf.

- 🔄 Continuous Integration

  - Linting for Cargo.toml files ([#110](https://github.com/microsoft/oxidizer/pull/110))
  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Make it to_redacted_string to avoid annoying downstream conflicts. ([#143](https://github.com/microsoft/oxidizer/pull/143))
  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))

## [0.7.0] - 2025-12-05

- ✨ Features

  - Improve data_privacy UX ([#89](https://github.com/microsoft/oxidizer/pull/89))

## [0.4.0] - 2025-11-27

- ✨ Features

  - Major improvements in the data_privacy crate ([#50](https://github.com/microsoft/oxidizer/pull/50))
  - Introduce the ohno and ohno_macros crates ([#53](https://github.com/microsoft/oxidizer/pull/53))
  - Introduce the #[classified] macro ([#48](https://github.com/microsoft/oxidizer/pull/48))
  - Make RedactionEngine cloneable. ([#13](https://github.com/microsoft/oxidizer/pull/13))

- 📚 Documentation

  - A few doc-related fixes ([#80](https://github.com/microsoft/oxidizer/pull/80))
  - Add logos and favicons to our crate docs ([#44](https://github.com/microsoft/oxidizer/pull/44))
  - Add some panache to the repo ([#14](https://github.com/microsoft/oxidizer/pull/14))

- ✔️ Tasks

  - A few fixes ([#22](https://github.com/microsoft/oxidizer/pull/22))
  - Add add-crate.ps1 which initializes a new crate folder in the repo ([#19](https://github.com/microsoft/oxidizer/pull/19))
  - Get CHANGELOG and version bump handling under control ([#17](https://github.com/microsoft/oxidizer/pull/17))

- 🧩 Miscellaneous

  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))

## [0.3.0] - 2025-09-15

- 🧩 Miscellaneous

  - Fixes to enable producing a proper crates.io version ([#11](https://github.com/microsoft/oxidizer/pull/11))
  - Organize changelogs ([#8](https://github.com/microsoft/oxidizer/pull/8))

## [0.2.9] - 2025-09-11

- 🧩 Miscellaneous

  - Bump version for packages: -p data_privacy_macros -p data_privacy
  - One more bump

## [0.2.8] - 2025-09-11

- 🧩 Miscellaneous

  - Bump version for packages: -p data_privacy_macros
  - Another bump

## [0.2.7] - 2025-09-10

- 🧩 Miscellaneous

  - Bump version for packages: -p data_privacy_macros
  - Another bump

## [0.2.6] - 2025-09-10

- ✔️ Tasks

  - Release
  - Release

- 🧩 Miscellaneous

  - Bump version for packages: -p data_privacy_macros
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
