# Changelog

## [0.8.0] - 2026-12-09

- Breaking: Replace `Origin::from_parts` with `Origin::try_from_parts` and reject userinfo, invalid ports, and malformed origins.
- Move `url.full` redaction rules into `RedactedDisplay` for `Uri` and add `PathAndQuery::is_templated`.
- Update the local requirement for `data_privacy` from `^0.13.3` to `^0.13.4`.
- Update the local requirement for `templated_uri_macros` from `=0.7.2` to `=0.8.0`.

## [0.7.2] - 2026-11-24

- Update the URI macro parser dependency.
- Expand URI parsing, escaping, optional parameters, and redaction regression coverage.
- Update the local requirement for `data_privacy` from `^0.13.2` to `^0.13.3`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `templated_uri_macros` from `=0.7.1` to `=0.7.2`.

## [0.7.1] - 2026-11-02

- Update privacy, error, and benchmark requirements. Use version 0.7.1 for all Templated URI
  packages. URI expansion behavior does not change.
- Update the requirement for local package `data_privacy` from `0.13.1` to `0.13.2`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `templated_uri_macros` from `=0.7.0` to `=0.7.1`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.7.0] - 2026-10-20

- Rename the public `_documentation` module to `documentation`.
- Update local dependency requirements: data_privacy ^0.13.0 -> 0.13.1; ohno ^0.5.2 -> 0.5.3; templated_uri_macros =0.6.0 -> 0.7.0.

## [0.6.0] - 2026-09-10

### Breaking

- Public APIs now use `Sensitive` from `data_privacy 0.13.0`, matching the
  coordinated data-privacy release line.

### Maintenance

- Now requires `0.13.0` of `data_privacy`
- Now requires `0.5.2` of `ohno`
- Now requires `0.6.0` of `templated_uri_macros`

## [0.5.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.5.0` of `ohno`
  - Now requires `0.5.0` of `templated_uri_macros`

## [0.4.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - hide documentation modules from public API ([#635](https://github.com/microsoft/oxidizer/pull/635))
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.4.0` of `templated_uri_macros`

## [0.3.6] - 2026-07-31

- 🐛 Bug Fixes

  - require `templated_uri_macros` 0.3 to prevent Cargo from unifying macros across incompatible runtime lines

## [0.3.5] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.12.4` of `data_privacy`
  - Now requires `0.3.9` of `ohno`
  - Now requires `0.2.7` of `templated_uri_macros`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - reuse the rendered path across build and routing ([#559](https://github.com/microsoft/oxidizer/pull/559))
  - optimize the per-request URI hot path ([#556](https://github.com/microsoft/oxidizer/pull/556))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.3.4] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.12.3` of `data_privacy`
  - Now requires `0.3.8` of `ohno`
  - Now requires `0.2.6` of `templated_uri_macros`

- ✨ Features

  - implement RedactedDisplay/RedactedDebug for BasePath and BaseUri ([#489](https://github.com/microsoft/oxidizer/pull/489))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))
  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.3] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

- ✨ Features

  - implement RedactedDisplay/RedactedDebug for BasePath and BaseUri ([#489](https://github.com/microsoft/oxidizer/pull/489))

- ✔️ Tasks

  - release all packages for MSRV 1.93 ([#492](https://github.com/microsoft/oxidizer/pull/492))

## [0.3.2] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.12.2` of `data_privacy`
  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.2.4` of `templated_uri_macros`
  - Now requires `0.2.4` of `templated_uri_macros_impl`

- ✨ Features

  - implement RedactedDisplay/RedactedDebug for BasePath and BaseUri ([#489](https://github.com/microsoft/oxidizer/pull/489))

## [0.3.1] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.12.1` of `data_privacy`
  - Now requires `0.10.1` of `data_privacy_macros_impl`

## [0.3.0] - 2026-06-04

- ⚠️ Breaking

  - bump `data_privacy` to 0.12.0

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)

- ✨ Features

  - add serde Deserialize for Uri and PathAndQuery ([#473](https://github.com/microsoft/oxidizer/pull/473))

## [0.2.3] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.11.2` of `data_privacy`
  - Now requires `0.9.2` of `data_privacy_macros`
  - Now requires `0.9.2` of `data_privacy_macros_impl`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.2.2` of `templated_uri_macros`
  - Now requires `0.2.2` of `templated_uri_macros_impl`

- ✨ Features

  - add `TryFrom<&str>` for `PathAndQuery` ([#464](https://github.com/microsoft/oxidizer/pull/464))
  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))
  - add try_effective_port method ([#451](https://github.com/microsoft/oxidizer/pull/451))
  - add effective_port and make port return explicit port ([#438](https://github.com/microsoft/oxidizer/pull/438))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.2.2] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.11.1` of `data_privacy`
  - Now requires `0.9.1` of `data_privacy_macros`
  - Now requires `0.9.1` of `data_privacy_macros_impl`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.2.1` of `templated_uri_macros`
  - Now requires `0.2.1` of `templated_uri_macros_impl`

- ✨ Features

  - add effective_port and make port return explicit port ([#438](https://github.com/microsoft/oxidizer/pull/438))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.2.1] - 2026-05-25

- ✨ Features

  - add effective_port and make port return explicit port ([#438](https://github.com/microsoft/oxidizer/pull/438))

## [0.2.0] - 2026-05-11

- ✨ Features

  - Support `Option<T>` fields in `#[templated]` structs for RFC 6570 undefined variable semantics. When a field is `None`, it is omitted from the rendered URI, including any associated prefix or separator. ([#408](https://github.com/microsoft/oxidizer/pull/408))

- ⚠️ Breaking

    API review and overall cleanup ([#391](https://github.com/microsoft/oxidizer/pull/391)). Many breaking changes across the crate. 
    Review call sites against the updated API surface. Highlights:

    - Dropped the `Uri` prefix from most types (e.g. `UriPath` → `PathAndQuery`, `UriTemplate` → `PathAndQueryTemplate`, `UriSafe*` → `Escaped*`, `UriParam` → `Escape`, `UriUnsafeParam` → `Raw`), and renamed several other types and methods for consistency (e.g. `ValidationError` → `UriError`, `Uri::to_http_path()` → `Uri::to_path_and_query()`).
    - `Origin` (and `BaseUri`) now accept any URI scheme, not just HTTP/HTTPS; `Origin::port()` returns `Option<u16>` and `Origin::try_from_parts` was replaced by the infallible `Origin::from_parts`.
    - `PathAndQuery` now mirrors `Uri` for redaction: it implements `RedactedDisplay`/`RedactedDebug` and `to_string()` returns a `Sensitive<String>`.
    - Refined the `PathAndQueryTemplate` trait: added `render()`, removed `Display`/`to_uri_string()`/`into_uri()`, and swapped the meanings of `template()` and `format_template()`.
    - Renamed `Path` → `PathAndQuery` and `PathTemplate` → `PathAndQueryTemplate`; the crate no longer re-exports `http::uri::PathAndQuery`. Reach for `http::uri::PathAndQuery` (or via `templated_uri::http::uri::PathAndQuery`) when you need the underlying validated http type.
    - Removed the `http` re-export module; `Authority` and `Scheme` are now re-exported at the crate root (`Parts` is no longer re-exported).

## [0.1.2] - 2026-04-16

- ✨ Features

  - add support for `ErrorLabel` and bump `ohno` version

## [0.1.1] - 2026-04-10

- ✨ Features

  - Support redaction suppression. ([#332](https://github.com/microsoft/oxidizer/pull/332))

- 🐛 Bug Fixes

  - restore const on UriSafeString::from_static ([#328](https://github.com/microsoft/oxidizer/pull/328))

- 📚 Documentation

  - fix BaseUri docs to reflect path prefix support ([#327](https://github.com/microsoft/oxidizer/pull/327))

- ♻️ Code Refactoring

  - use re-exported macros instead of importing templated_uri_macros directly ([#324](https://github.com/microsoft/oxidizer/pull/324))
