# Changelog

## [0.4.3] - 2026-12-09

- Update exact dependency pin for `fundle_macros_impl` and align with the `fundle` version group at `0.4.3`.
- Update the local requirement for `fundle_macros_impl` from `=0.4.2` to `=0.4.3`.

## [0.4.2] - 2026-11-24

- Update the private bundle macro shim and aligned implementation requirement.
- Update the local requirement for `fundle_macros_impl` from `=0.4.1` to `=0.4.2`.

## [0.4.1] - 2026-10-20

- Refresh published macro documentation and private implementation metadata.
- Update local dependency requirements: fundle_macros_impl =0.4.0 -> 0.4.1.

## [0.4.0] - 2026-09-10

### Maintenance

- Now requires `0.4.0` of `fundle_macros_impl`

## [0.3.5] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.3.5` of `fundle_macros_impl`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.3.4] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.3.4` of `fundle_macros_impl`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.3] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.3.3` of `fundle_macros_impl`

## [0.3.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `fundle_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - Improve builder UX. ([#57](https://github.com/microsoft/oxidizer/pull/57))
  - Migrate byte_sequences to GitHub ([#56](https://github.com/microsoft/oxidizer/pull/56))

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))
  - A few doc-related fixes ([#80](https://github.com/microsoft/oxidizer/pull/80))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))
  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))

- 🔄 Continuous Integration

  - Linting for Cargo.toml files ([#110](https://github.com/microsoft/oxidizer/pull/110))
  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))
  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))
  - byte_sequences -> bytesbuf ([#58](https://github.com/microsoft/oxidizer/pull/58))

## [0.3.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.3.1` of `fundle_macros_impl`

- ✨ Features

  - Improve builder UX. ([#57](https://github.com/microsoft/oxidizer/pull/57))
  - Migrate byte_sequences to GitHub ([#56](https://github.com/microsoft/oxidizer/pull/56))

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))
  - A few doc-related fixes ([#80](https://github.com/microsoft/oxidizer/pull/80))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))
  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))

- 🔄 Continuous Integration

  - Linting for Cargo.toml files ([#110](https://github.com/microsoft/oxidizer/pull/110))
  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))
  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))
  - byte_sequences -> bytesbuf ([#58](https://github.com/microsoft/oxidizer/pull/58))

## [0.3.0] - 2025-11-20

- ✨ Features

  - Migrate bytesbuf to GitHub ([#56](https://github.com/microsoft/oxidizer/pull/56))

## [0.2.1] - 2025-11-14

- 📚 Documentation

  - Add logos and favicons to our crate docs ([#44](https://github.com/microsoft/oxidizer/pull/44))

- 🧩 Miscellaneous

  - Bump version. ([#49](https://github.com/microsoft/oxidizer/pull/49))

## [0.2.0] - 2025-10-21

- ✨ Features

  - Add fundle ([#39](https://github.com/microsoft/oxidizer/pull/39))

- ✔️ Tasks

  - Add logo files and other readme cleanup ([#40](https://github.com/microsoft/oxidizer/pull/40))
