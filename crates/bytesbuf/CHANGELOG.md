# Changelog

## [0.16.0] - 2026-12-02

- Document application-owned memory providers and `OpaqueMemory` at library builder boundaries. General-purpose tests and benchmarks share a lazy pool.
- Breaking: Update crates that exchange types from `seismograph_io` together. This release uses incompatible dependency versions.
- Document equivalent mutations without changing buffer behavior.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Use published `plurality` `^0.2.4` instead of local `^0.2.5`.
- Update the local requirement for `seismograph_io` from `^0.6.0` to `^0.7.0`.
- Use published `plurality` `^0.2.4` instead of the local path-only dependency in development dependencies.

## [0.15.0] - 2026-11-24

- Breaking: Update buffer recording to the new Seismograph contracts.
- Expand buffer boundaries, memory lifetime, vectored access, and synchronization regression coverage.
- Stop forwarding `seismograph` to Performables. The feature retains buffer I/O recording.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `plurality` from `^0.2.4` to `^0.2.5`.
- Update the local requirement for `seismograph_io` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.2` to `^0.12.3`.

## [0.14.0] - 2026-11-06

- Add conversion from `GlobalPool` to `OpaqueMemory` for memory-provider builders.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `seismograph`, `seismograph_io`.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.
- Update the local `seismograph_io` requirement from `0.4.0` to `0.5.0`.

## [0.13.0] - 2026-11-02

- Update dependencies to use the Seismograph 0.4.0 packages. This release does not change the buffer
  implementation.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `plurality` from `0.2.3` to `0.2.4`.
- Update the requirement for local package `seismograph_io` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `thread_aware` from `0.12.1` to `0.12.2`.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.12.0] - 2026-10-20

- The public API exposes types from `seismograph`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: performables ^0.2.0 -> 0.3.0; plurality ^0.2.2 -> 0.2.3; seismograph_io ^0.2.0 -> 0.3.0; thread_aware ^0.12.0 -> 0.12.1.

## [0.11.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.2.0` of `performables`
  - Now requires `0.2.0` of `seismograph_io`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.10.0] - 2026-09-10

### Maintenance

- Now requires `0.12.0` of `thread_aware`

### Breaking

- adopt thread_aware_core across workspace ([#721](https://github.com/microsoft/oxidizer/pull/721))

### Tasks

- raise MSRV to Rust 1.95 ([#716](https://github.com/microsoft/oxidizer/pull/716))

## [0.9.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.11.0` of `thread_aware`

- 🐛 Bug Fixes

  - declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))
  - declare dependency features where the API is used ([#659](https://github.com/microsoft/oxidizer/pull/659))

## [0.8.0] - 2026-08-09

- ⚠️ Breaking

  - support `no_std`; the hosted API moved behind a new `std` feature ([#615](https://github.com/microsoft/oxidizer/pull/615))

    The crate itself now requires only `alloc`. The global memory pool, the standard I/O adapters, and metrics need the `std` feature, which is enabled by default. Builds using `default-features = false` must add `std` to keep `mem::GlobalPool`, `BytesBufWriter`, and the `std::io` integrations.

  - Now requires `0.9.0` of `thread_aware`

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))
  - Now requires `0.2.1` of `plurality`

- 🐛 Bug Fixes

  - guard total capacity against overflow at growth sites ([#593](https://github.com/microsoft/oxidizer/pull/593))

## [0.7.0] - 2026-07-24

- ⚠️ Breaking

  - replace generic num_traits numeric API with concrete-typed methods ([#591](https://github.com/microsoft/oxidizer/pull/591))

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))
  - support type erasure of pooled handles to unsized types ([#585](https://github.com/microsoft/oxidizer/pull/585))

- 🐛 Bug Fixes

  - scale Linux sysinfo memory by mem_unit ([#594](https://github.com/microsoft/oxidizer/pull/594))
  - make BytesView hash independent of span segmentation ([#590](https://github.com/microsoft/oxidizer/pull/590))

- 🏗️ Build System

  - adopt cargo-anvil check catalog (github backend) ([#534](https://github.com/microsoft/oxidizer/pull/534))

## [0.6.0] - 2026-07-07

- ⚠️ Breaking

  - make MemoryShared thread-aware ([#539](https://github.com/microsoft/oxidizer/pull/539))
  - Now requires `0.8.0` of `thread_aware`

- 🐛 Bug Fixes

  - size numeric reads by T::Bytes and read unaligned for FromBytes soundness ([#528](https://github.com/microsoft/oxidizer/pull/528))
  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - fuse single-span read/write fast paths + bootstrap benchmarking agent docs ([#518](https://github.com/microsoft/oxidizer/pull/518))

- ✔️ Tasks

  - upgrade alloc_tracker from 0.5.25 to 0.6.0 ([#513](https://github.com/microsoft/oxidizer/pull/513))
  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

- ♻️ Code Refactoring

  - rename doc/ directory to docs/ for convention consistency ([#522](https://github.com/microsoft/oxidizer/pull/522))

- 🔄 Continuous Integration

  - run cargo udeps with and without --all-targets; remove unused dev-dependencies ([#527](https://github.com/microsoft/oxidizer/pull/527))

## [0.5.6] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.7.5` of `thread_aware`

- 🐛 Bug Fixes

  - size numeric reads by T::Bytes and read unaligned for FromBytes soundness ([#528](https://github.com/microsoft/oxidizer/pull/528))
  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ⚡ Performance

  - fuse single-span read/write fast paths + bootstrap benchmarking agent docs ([#518](https://github.com/microsoft/oxidizer/pull/518))

- ♻️ Code Refactoring

  - rename doc/ directory to docs/ for convention consistency ([#522](https://github.com/microsoft/oxidizer/pull/522))

## [0.5.5] - 2026-06-18

- ✨ Features

  - add BytesView::to_vec() ([#495](https://github.com/microsoft/oxidizer/pull/495))

- 🐛 Bug Fixes

  - correct put_bytes panic docs ([#496](https://github.com/microsoft/oxidizer/pull/496))

## [0.5.4] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

## [0.5.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.5.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))

## [0.5.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

## [0.5.0] - 2026-05-18

- ⚠️ Breaking

  - update thread-awareness APIs and memory-affinity types to `thread_aware` 0.7

## [0.4.2] - 2026-04-09

- ✨ Features

  - add bytesbuf_global_pool_instances_total metric ([#352](https://github.com/microsoft/oxidizer/pull/352))

## [0.4.1] - 2026-03-20

- ✔️ Tasks

  - implement `From<BytesView>` for `Bytes`

## [0.4.0] - 2026-02-26

- ✨ Features

  - add BytesBuf::split_off_remaining ([#286](https://github.com/microsoft/oxidizer/pull/286))
  - reduce unnecessary reference count jiggling ([#283](https://github.com/microsoft/oxidizer/pull/283))
  - add missing Eq implementation for BytesView ([#281](https://github.com/microsoft/oxidizer/pull/281))
  - impl ThreadAware for GlobalPool ([#273](https://github.com/microsoft/oxidizer/pull/273))
  - clamp minimum reservation size in BytesBufWriter ([#277](https://github.com/microsoft/oxidizer/pull/277))
  - improve ergonomics of BytesView::as_read() ([#272](https://github.com/microsoft/oxidizer/pull/272))
  - make BytesBufWriter owning via into_writer() ([#274](https://github.com/microsoft/oxidizer/pull/274))

## [0.3.0] - 2026-02-13

- ✨ Features

  - GlobalPool uses smaller memory blocks for smaller reservation requests ([#254](https://github.com/microsoft/oxidizer/pull/254))
  - Improve how memory block metadata is exposed in API ([#248](https://github.com/microsoft/oxidizer/pull/248))
  - remove implicit `Sized` requirement from `BytesBuf::as_write` method ([#249](https://github.com/microsoft/oxidizer/pull/249))

- ✔️ Tasks

  - Improve our crate's repository property. ([#246](https://github.com/microsoft/oxidizer/pull/246))

- 🔄 Continuous Integration

  - automatically publish release notes ([#247](https://github.com/microsoft/oxidizer/pull/247))

## [0.2.2] - 2026-01-15

- 📚 Documentation

  - A few doc-related fixes ([#198](https://github.com/microsoft/oxidizer/pull/198))

## [0.2.1] - 2026-01-07

- ✨ Features

  - Migrate bytesbuf_io from private repo ([#181](https://github.com/microsoft/oxidizer/pull/181))

- 🐛 Bug Fixes

  - Replace removed doc_auto_cfg feature with doc_cfg ([#178](https://github.com/microsoft/oxidizer/pull/178))

- ✔️ Tasks

  - Bump bytesbuf and bytesbuf_io version numbers to re-trigger publishing ([#188](https://github.com/microsoft/oxidizer/pull/188))

## [0.2.0] - 2026-01-02

- ✨ Features

  - Next iteration of bytesbuf tinkering ([#171](https://github.com/microsoft/oxidizer/pull/171))
  - continued bytesbuf tidying ([#132](https://github.com/microsoft/oxidizer/pull/132))
  - Replace BytesBuf::inspect() with peek() that returns BytesView ([#128](https://github.com/microsoft/oxidizer/pull/128))

- 📚 Documentation

  - Normalize feature handling for docs.rs ([#153](https://github.com/microsoft/oxidizer/pull/153))
  - Fix the CI badge ([#154](https://github.com/microsoft/oxidizer/pull/154))

- ✔️ Tasks

  - Replace cargo-rdme by cargo-doc2readme ([#148](https://github.com/microsoft/oxidizer/pull/148))
  - cleanup bytesbuf docs ([#122](https://github.com/microsoft/oxidizer/pull/122))

- 🔄 Continuous Integration

  - Add spell checker ([#158](https://github.com/microsoft/oxidizer/pull/158))

- 🧩 Miscellaneous

  - Add bytesbuf vs bytes benchmark suite for read/write operations ([#162](https://github.com/microsoft/oxidizer/pull/162))

## [0.1.2] - 2025-12-10

- ✔️ Tasks

  - publish bytesbuf 0.1.2 ([#117](https://github.com/microsoft/oxidizer/pull/117))
  - publish bytesbuf 0.1.1 ([#116](https://github.com/microsoft/oxidizer/pull/116))
  - Enable the missing_docs compiler lint. ([#102](https://github.com/microsoft/oxidizer/pull/102))
  - Enable unwrap_used and panic clippy lints ([#67](https://github.com/microsoft/oxidizer/pull/67))

- 🔄 Continuous Integration

  - Always pass some tests when there isn't enough memory available ([#109](https://github.com/microsoft/oxidizer/pull/109))
  - Linting for Cargo.toml files ([#110](https://github.com/microsoft/oxidizer/pull/110))
  - Add license check for dependencies ([#105](https://github.com/microsoft/oxidizer/pull/105))

- 🧩 Miscellaneous

  - Enable the allow_attribute lint and fix warnings. ([#111](https://github.com/microsoft/oxidizer/pull/111))
  - Increase consistency of a few little things here and there ([#65](https://github.com/microsoft/oxidizer/pull/65))
  - byte_sequences -> bytesbuf ([#58](https://github.com/microsoft/oxidizer/pull/58))
