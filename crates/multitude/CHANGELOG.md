# Changelog

## [0.16.0] - 2026-12-02

- Breaking: Update crates that exchange types from `bytesbuf` and `multitude_macros` together. This release uses incompatible dependency versions.
- Simplify private arena chunk replacement without changing allocation or serialization behavior.
- Extend allocation, refund, and custom-deserializer tests.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `multitude_macros` from `=0.15.0` to `=0.16.0`.

## [0.15.0] - 2026-11-24

- Breaking: Update BytesBuf integration to its new defining contracts.
- Expand arena ownership, synchronization, allocation, and Serde regression coverage.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `multitude_macros` from `=0.14.0` to `=0.15.0`.

## [0.14.0] - 2026-11-06

- Update published local dependency requirements. No direct source change.
- Keep the `multitude` macro companions at the same version.
- Breaking: Public APIs expose types from packages with incompatible releases:
  `bytesbuf`, `multitude_macros`, `seismograph`, `seismograph_io`.
- Update the local `bytesbuf` requirement from `0.13.0` to `0.14.0`.
- Update the local `multitude_macros` requirement from `0.13.0` to `0.14.0`.

## [0.13.0] - 2026-11-02

- Release arena chunk references through raw pointers. The final deallocation no longer leaves a
  live reference to freed storage.
- Update Bytesbuf and benchmark requirements. Use version 0.13.0 for all Multitude packages.
- Update the requirement for local package `bytesbuf` from `0.12.0` to `0.13.0`.
- Update the requirement for local package `multitude_macros` from `=0.12.0` to `=0.13.0`.
- Update the development requirement for `gungraun` from `=0.19.4` to `=0.20.0`.

## [0.12.0] - 2026-10-20

- The public API exposes types from `bytesbuf`; upgrading to its incompatible release changes those public type identities.
- Update local dependency requirements: bytesbuf ^0.11.0 -> 0.12.0; multitude_macros =0.11.1 -> 0.12.0.

## [0.11.0] - 2026-10-05

- ⚠️ Breaking

  - Now requires `0.11.0` of `bytesbuf`

- ⚡ Performance

  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

## [0.10.0] - 2026-09-10

### Breaking

- Now requires `0.10.0` of `bytesbuf`

### Maintenance

- Now requires `0.10.0` of `multitude_macros`

### Tasks

- raise MSRV to Rust 1.95 ([#716](https://github.com/microsoft/oxidizer/pull/716))

## [0.9.0] - 2026-08-27

- ⚠️ Breaking

  - Now requires `0.9.0` of `bytesbuf`

- 🧩 Miscellaneous

  - Address leftover feedback from PR #673 ([#675](https://github.com/microsoft/oxidizer/pull/675))

## [0.8.0] - 2026-08-09

- ⚠️ Breaking

  - trait-object handles are no longer thin ([#617](https://github.com/microsoft/oxidizer/pull/617))

    `Box<T>`, `Rc<T>`, and `Arc<T>` stay 8 bytes on 64-bit for sized values, `str`, and `[T]`, but a pointee carrying vtable metadata now stores that vtable in the handle, making such handles one word wider. The former guarantee of 8 bytes for every `T` no longer covers trait objects or custom DSTs with trait-object tails.

  - smart-pointer pointees are bounded by `SmartPointerPointee` rather than `ptr_meta::Pointee` ([#617](https://github.com/microsoft/oxidizer/pull/617))

    `Box`, `Rc`, `Arc`, `Cow`, and the `Arena::alloc_dst_*` families accept only pointees whose metadata is `()`, `usize`, or `DynMetadata`. Downstream generic code bounded on `ptr_meta::Pointee` must switch to `multitude::SmartPointerPointee`.

  - Now requires `0.8.0` of `bytesbuf`

- ✨ Features

  - support trait object coercion ([#617](https://github.com/microsoft/oxidizer/pull/617))

    Adds `Coercion`, the `coerce!` macro, and `Box::unsize`, `Rc::unsize`, `Rc::unsize_pin`, `Arc::unsize`, and `Arc::unsize_pin`, which convert an owner into a trait-object owner without moving or reallocating the value.

  - `UnwindSafe` and `RefUnwindSafe` impls for the smart pointers
  - the `bytesbuf` feature now also enables `bytesbuf/std`

- 🐛 Bug Fixes

  - allow borrowed type arguments in trait-object coercion ([#624](https://github.com/microsoft/oxidizer/pull/624))
  - eliminate missed mutation cases ([#610](https://github.com/microsoft/oxidizer/pull/610))

- 🔧 Maintenance

  - Now requires Rust `1.93.1` ([#629](https://github.com/microsoft/oxidizer/pull/629))
  - Now requires `0.1.1` of `multitude_macros`

## [0.7.1] - 2026-07-24

- 🔧 Maintenance

  - Now requires `0.7.0` of `bytesbuf`

- ✨ Features

  - release bytesbuf v0.7.0 and 23 additional packages
  - add fallible streaming and generation stats ([#605](https://github.com/microsoft/oxidizer/pull/605))
  - harden arena pinning and deserialization APIs ([#601](https://github.com/microsoft/oxidizer/pull/601))
  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

## [0.6.1] - 2026-07-07

- 🔧 Maintenance

  - Now requires `0.6.0` of `bytesbuf`

- ✨ Features

  - Adopt custom AllocError type for Ralf-compatibility ([#536](https://github.com/microsoft/oxidizer/pull/536))
  - Introduce Alloc<T> and reintroduce Rc<T> ([#521](https://github.com/microsoft/oxidizer/pull/521))
  - add arena-backed hashbrown HashMap/HashSet support ([#517](https://github.com/microsoft/oxidizer/pull/517))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

- ✔️ Tasks

  - re-release all packages with LFS-free tarballs ([#531](https://github.com/microsoft/oxidizer/pull/531))

## [0.5.1] - 2026-06-26

- 🔧 Maintenance

  - Now requires `0.5.6` of `bytesbuf`

- ✨ Features

  - add arena-backed hashbrown HashMap/HashSet support ([#517](https://github.com/microsoft/oxidizer/pull/517))

- 🐛 Bug Fixes

  - exclude non-source artifacts from published crates via include allowlist ([#526](https://github.com/microsoft/oxidizer/pull/526))

## [0.3.1] - 2026-06-18

- 🔧 Maintenance

  - Now requires `0.5.5` of `bytesbuf`

## [0.2.0] - 2026-06-11

- 🔧 Maintenance

  - Now requires `0.5.4` of `bytesbuf`
  - Now requires `0.7.4` of `thread_aware`
  - Now requires `0.7.4` of `thread_aware_macros`
  - Now requires `0.7.3` of `thread_aware_macros_impl`

- ✨ Features

  - Rewrite the multitude crate ([#471](https://github.com/microsoft/oxidizer/pull/471))

## [0.1.3] - 2026-06-04

- 🔧 Maintenance

  - bump `thread_aware` to 0.7.3 (includes derive macro updates via `thread_aware_macros_impl` 0.7.2)

## [0.1.2] - 2026-06-02

- 🔧 Maintenance

  - Now requires `0.5.2` of `bytesbuf`
  - Now requires `0.7.2` of `thread_aware`
  - Now requires `0.7.2` of `thread_aware_macros`
  - Now requires `0.7.1` of `thread_aware_macros_impl`

- ✨ Features

  - release all packages for MSRV increment ([#463](https://github.com/microsoft/oxidizer/pull/463))

- 🐛 Bug Fixes

  - gate gungraun to linux ([#456](https://github.com/microsoft/oxidizer/pull/456))
  - examples collision ([#455](https://github.com/microsoft/oxidizer/pull/455))
  - tighten allocator safety proofs and docs ([#443](https://github.com/microsoft/oxidizer/pull/443))
  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ⚡ Performance

  - split allocator hot paths from cold refill/oversized… ([#442](https://github.com/microsoft/oxidizer/pull/442))

- ✔️ Tasks

  - Tidy cargo dependencies to unbreak publishing ([#466](https://github.com/microsoft/oxidizer/pull/466))
  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- ♻️ Code Refactoring

  - consolidate unsafe idioms behind shared helpers ([#447](https://github.com/microsoft/oxidizer/pull/447))

## [0.1.1] - 2026-06-01

- 🔧 Maintenance

  - Now requires `0.7.1` of `thread_aware`
  - Now requires `0.7.1` of `thread_aware_macros`

- 🐛 Bug Fixes

  - gate gungraun to linux ([#456](https://github.com/microsoft/oxidizer/pull/456))
  - examples collision ([#455](https://github.com/microsoft/oxidizer/pull/455))
  - tighten allocator safety proofs and docs ([#443](https://github.com/microsoft/oxidizer/pull/443))
  - ensure that `cargo test` passes on a clean checkout ([#441](https://github.com/microsoft/oxidizer/pull/441))

- ⚡ Performance

  - split allocator hot paths from cold refill/oversized… ([#442](https://github.com/microsoft/oxidizer/pull/442))

- ✔️ Tasks

  - bump MSRV to 1.91 and refresh dependencies ([#457](https://github.com/microsoft/oxidizer/pull/457))
  - bump templated_uri version ([#444](https://github.com/microsoft/oxidizer/pull/444))

- ♻️ Code Refactoring

  - consolidate unsafe idioms behind shared helpers ([#447](https://github.com/microsoft/oxidizer/pull/447))

## [0.1.0] - 2026-05-21

- ✨ Features

  - Initial release of the `multitude` arena allocator.
