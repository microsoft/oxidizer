# Changelog

## [0.17.0] - 2026-12-02

- Reuse a lazy memory provider in `HttpBodyBuilder::new_fake` and related test fixtures instead of creating a pool for each call.
- Breaking: `uri_template_label` returns `None` for plain paths unless an explicit label is present. Use a typed template or explicit label.
- Breaking: Update crates that exchange types from `bytesbuf` together. This release uses incompatible dependency versions.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `recoverable` from `^0.3.1` to `^0.3.2`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.7.3`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.
- Use published `ohno` `^0.5.4` instead of the local path-only dependency in development dependencies.

## [0.16.0] - 2026-11-24

- Breaking: Use body-owned options and the new body-builder signatures.
- Replace rewrap with HttpBody::map and Content or StreamingBody.
- Retain buffering limits and body options across content transformations.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `templated_uri` from `^0.7.1` to `^0.7.2`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.

## [0.15.0] - 2026-11-06

- Accept `impl Into<OpaqueMemory>` in `HttpBodyBuilder::new`. Callers can pass
  `GlobalPool` directly without an explicit conversion.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `seismograph`, `seismograph_io`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `tick` requirement from `0.9.0` to `0.9.1`.

## [0.14.0] - 2026-11-02

- Breaking: Replace `HttpBodyBuilder::with_custom_memory` with
  `HttpBodyBuilder::new(OpaqueMemory::new(provider), clock)`.
- Breaking: Pass `OpaqueMemory` instead of `GlobalPool` to `HttpBodyBuilder::new`.
- Keep each memory provider's behavior when cloning body builders or moving them between threads.
  Existing body storage and streaming policies do not change.
- Simplify public HTTP and body documentation.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `ohno` from `0.5.3` to `0.5.4`.
- Update the requirement for local package `recoverable` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `templated_uri` from `0.7.0` to `0.7.1`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the requirement for local package `tick` from `0.8.0` to `0.9.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.13.0] - 2026-10-20

- The public API exposes types from `bytesbuf`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: bytesbuf ^0.11.0 -> 0.12.0; layered ^0.3.7 -> 0.3.8; ohno ^0.5.2 -> 0.5.3; recoverable ^0.2.0 -> 0.3.0; templated_uri ^0.6.0 -> 0.7.0; thread_aware ^0.12.0 -> 0.12.1; tick ^0.7.1 -> 0.8.0.

## [0.12.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.11.0` of `bytesbuf`
  - Now requires `0.7.1` of `tick`

- ⚡ Performance

  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- ♻️ Code Refactoring

  - rename _documentation modules to documentation ([#786](https://github.com/microsoft/oxidizer/pull/786))

## [0.11.1] - 2026-09-16

- ✨ Features

  - add HTTP response decompression ([#746](https://github.com/microsoft/oxidizer/pull/746))

## [0.11.0] - 2026-09-10

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))
- Now requires `0.10.0` of `bytesbuf`
- Now requires `0.3.7` of `layered`
- Now requires `0.5.2` of `ohno`
- Now requires `0.6.0` of `templated_uri`
- Now requires `0.12.0` of `thread_aware`
- Now requires `0.7.0` of `tick`

## [0.10.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.9.0` of `bytesbuf`
  - Now requires `0.5.0` of `ohno`
  - Now requires `0.5.0` of `templated_uri`
  - Now requires `0.11.0` of `thread_aware`
  - Now requires `0.6.0` of `tick`

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))
  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

## [0.9.0] - 2026-08-09

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))

- ⚠️ Breaking

  - hide documentation modules from public API ([#635](https://github.com/microsoft/oxidizer/pull/635))
  - Now requires `0.8.0` of `bytesbuf`
  - Now requires `0.4.0` of `ohno`
  - Now requires `0.2.0` of `recoverable`
  - Now requires `0.4.0` of `templated_uri`
  - Now requires `0.9.0` of `thread_aware`
  - Now requires `0.5.0` of `tick`

## [0.8.0] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`
  - Now requires `0.3.6` of `layered`
  - Now requires `0.3.9` of `ohno`
  - Now requires `0.3.5` of `templated_uri`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- ⚡ Performance

  - reuse the rendered path across build and routing ([#559](https://github.com/microsoft/oxidizer/pull/559))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

- 🔄 Continuous Integration

  - add cargo-machete for workspace-wide unused-dependency detection ([#578](https://github.com/microsoft/oxidizer/pull/578))

## [0.7.0] - 2026-07-07

- ⚠️ Breaking

  - make MemoryShared thread-aware ([#539](https://github.com/microsoft/oxidizer/pull/539))
  - Now requires `0.6.0` of `bytesbuf`
  - Now requires `0.8.0` of `thread_aware`
  - Now requires `0.4.0` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release a new version of tick crate (and dependents) ([#542](https://github.com/microsoft/oxidizer/pull/542))
  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.6.5] - 2026-07-01

- 🔧 Maintenance

  - Now requires `0.3.6` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))
  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.6.4] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.6` of `bytesbuf`
  - Now requires `0.3.5` of `layered`
  - Now requires `0.3.8` of `ohno`
  - Now requires `0.1.7` of `recoverable`
  - Now requires `0.3.4` of `templated_uri`
  - Now requires `0.7.5` of `thread_aware`
  - Now requires `0.3.5` of `tick`

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - release ohno 0.3.7 and cascade dependents ([#524](https://github.com/microsoft/oxidizer/pull/524))

## [0.6.3] - 2026-06-24

- 🔧 Maintenance

  - Now requires `0.3.7` of `ohno`

## [0.6.2] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.6.1] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.12.2` of `data_privacy`
  - Now requires `0.1.1` of `data_privacy_core`
  - Now requires `0.10.2` of `data_privacy_macros`
  - Now requires `0.10.2` of `data_privacy_macros_impl`
  - Now requires `0.3.4` of `layered`
  - Now requires `0.3.6` of `ohno`
  - Now requires `0.3.4` of `ohno_macros`
  - Now requires `0.1.6` of `recoverable`
  - Now requires `0.3.2` of `templated_uri`
  - Now requires `0.2.4` of `templated_uri_macros`
  - Now requires `0.2.4` of `templated_uri_macros_impl`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`
  - Now requires `0.3.4` of `tick`

## [0.6.0] - 2026-06-10

- 🔧 Maintenance

  - Now requires `0.12.1` of `data_privacy`
  - Now requires `0.10.1` of `data_privacy_macros_impl`
  - Now requires `0.3.3` of `layered`

- ⚠️ Breaking

  - improve working with response bodies ([#485](https://github.com/microsoft/oxidizer/pull/485))

- ⚡ Performance

  - reduce future sizes (up to 7x less) ([#483](https://github.com/microsoft/oxidizer/pull/483))

## [0.5.1] - 2026-06-05

- 🔧 Maintenance

  - bump `recoverable` to 0.1.5

## [0.5.0] - 2026-06-04

- 🔧 Maintenance

  - bump `ohno` to 0.3.5 (transitively updates `ohno_macros` to 0.3.3)
  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)
  - bump `templated_uri` to 0.3.0
  - bump `data_privacy` to 0.12.0

## [0.4.4] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.3.2` of `layered`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - Release all packages again to unbreak GitHub publishing (part N+1) ([#467](https://github.com/microsoft/oxidizer/pull/467))
  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.4.3] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `bytesbuf`
  - Now requires `0.11.2` of `data_privacy`
  - Now requires `0.9.2` of `data_privacy_macros`
  - Now requires `0.9.2` of `data_privacy_macros_impl`
  - Now requires `0.3.4` of `ohno`
  - Now requires `0.3.2` of `ohno_macros`
  - Now requires `0.1.4` of `recoverable`
  - Now requires `0.2.3` of `templated_uri`
  - Now requires `0.2.2` of `templated_uri_macros`
  - Now requires `0.2.2` of `templated_uri_macros_impl`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`
  - Now requires `0.3.2` of `tick`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- 🧩 Miscellaneous

  - Update tool versions ([#462](https://github.com/microsoft/oxidizer/pull/462))

## [0.4.2] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.11.1` of `data_privacy`
  - Now requires `0.9.1` of `data_privacy_macros`
  - Now requires `0.9.1` of `data_privacy_macros_impl`
  - Now requires `0.3.1` of `layered`
  - Now requires `0.3.3` of `ohno`
  - Now requires `0.3.1` of `ohno_macros`
  - Now requires `0.1.3` of `recoverable`
  - Now requires `0.2.2` of `templated_uri`
  - Now requires `0.2.1` of `templated_uri_macros`
  - Now requires `0.2.1` of `templated_uri_macros_impl`
  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`
  - Now requires `0.3.1` of `tick`

- 🐛 Bug Fixes

  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

## [0.4.1] - 2026-05-25

- 🔧 Maintenance

  - bump `templated_uri` to 0.2.1

## [0.4.0] - 2026-05-18

- ✨ Features

  - add `routing` module with `Router`, `RouterContext`, and `BaseUriConflict` for resolving the target `BaseUri` of outgoing requests
  - `HttpRequestBuilder::build` now attaches the original templated `templated_uri::Uri` as a request extension, which `Router::resolve_request_uri` uses so repeated in-place re-routings (e.g. fallback retries with `BaseUriConflict::UseRouted`) don't duplicate the base path prefix.

- ⚠️ Breaking

  - Rename `UrlTemplateLabel` to `UriTemplateLabel` and `RequestExt::url_template_label()` / `ExtensionsExt::url_template_label()` to `uri_template_label()`.
  - update HTTP body and extension APIs to `bytesbuf` 0.5, `thread_aware` 0.7, `tick` 0.3, and `templated_uri` 0.2

## [0.3.2] - 2026-04-22

- 🔧 Maintenance

  - bump `tick` to 0.2.2

## [0.3.1] - 2026-04-20

- ✨ Features

  - fine grained error labels ([#382](https://github.com/microsoft/oxidizer/pull/382))

## [0.3.0] - 2026-04-15

- ⚠️ Breaking

  - make RequestHandler super trait of Service ([#365](https://github.com/microsoft/oxidizer/pull/365))
  - `HttpError` now uses `ohno::ErrorLabel` ([#366](https://github.com/microsoft/oxidizer/pull/366))
  - add request/response timeouts and refactor body builder ([#362](https://github.com/microsoft/oxidizer/pull/362))

- ✨ Features

  - add extension methods for http::Extensions ([#356](https://github.com/microsoft/oxidizer/pull/356))

## [0.2.1] - 2026-03-24

- ✨ Features

  - introduce http_extensions crate ([#326](https://github.com/microsoft/oxidizer/pull/326))
