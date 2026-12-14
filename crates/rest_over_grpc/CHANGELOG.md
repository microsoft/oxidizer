# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.3] - 2026-12-09

- Declare required features on integration test targets and update inherited workspace dependency requirements.
- Update the local requirement for `http_path_template` from `^0.2.4` to `^0.2.5`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Update the local requirement for `routerama` from `^0.3.2` to `^0.3.3`.
- Update the local requirement for `routerama_build` from `=0.3.2` to `=0.3.3`.

## [0.3.2] - 2026-11-24

- Update routing generator and http-body-util requirements.
- Expand descriptor, HTTP rule, streaming, OpenAPI, and transcoding regression coverage.
- Update the local requirement for `http_path_template` from `^0.2.3` to `^0.2.4`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `routerama` from `^0.3.1` to `^0.3.2`.
- Update the local requirement for `routerama_build` from `=0.3.1` to `=0.3.2`.

## [0.3.1] - 2026-11-02

- Update routing, build-tool, and test dependencies. Use version 0.3.1 to match the Routerama
  packages. REST-over-gRPC behavior does not change.
- Update the requirement for local package `http_path_template` from `0.2.2` to `0.2.3`.
- Update the requirement for local package `layered` from `0.3.8` to `0.3.9`.
- Update the requirement for local package `routerama` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `routerama_build` from `=0.3.0` to `=0.3.1`.
- Update the development requirement for `protox` from `0.9.1` to `0.10.0`.
- Update the development requirement for `tokio` from `1.48.0` to `1.53.3`.

## [0.3.0] - 2026-10-20

- Require `Generator::generate()` callers to handle `std::io::Result`, enforce authorization/body limits, and correct transcoding and OpenAPI behavior.
- Update local dependency requirements: http_path_template ^0.2.1 -> 0.2.2; layered ^0.3.7 -> 0.3.8; routerama ^0.1.1 -> 0.3.0; routerama_build =0.1.1 -> 0.3.0.

## [0.2.1] - 2026-09-10

### Fixed

- Query parameter field paths are now limited to 64 levels of nesting. A deeper
  path is rejected with `Code::InvalidArgument` instead of being decoded ([#729](https://github.com/microsoft/oxidizer/pull/729)).

### Maintenance

- The `build` feature now requires `0.2.1` of `http_path_template`
- The `layered` feature now requires `0.3.7` of `layered`
- Now requires `0.1.1` of `routerama`
- The `build` feature now requires `0.1.1` of `routerama_build`

### Bug Fixes

- silence newly-firing clippy lints from Rust 1.98 ([#700](https://github.com/microsoft/oxidizer/pull/700))
- declare optional dependencies as dev-dependencies ([#658](https://github.com/microsoft/oxidizer/pull/658))

### Tasks

- raise MSRV to Rust 1.95 ([#716](https://github.com/microsoft/oxidizer/pull/716))

## [0.2.0] - 2026-07-24

### Added

- Initial release of `rest_over_grpc`, the framework-neutral runtime for transcoding
  gRPC services into REST/JSON endpoints.
- `Code::to_http_status` and `Code::from_http_status` for translating between
  gRPC and HTTP status codes.
- Build-time generation through `Generator`, `ServiceDefinition`, `HttpRule`,
  and `Binding`.
- Framework-neutral handling and response types: `Status`, `Context`,
  `HttpResponse`, `StreamingResponse`, and `TranscodeResponse`.
- Serde-based JSON⇄message transcoding through `decode_request` and
  `encode_response`, using `RequestBodyKind` and `ResponseBodyKind` and
  composing with `pbjson`-generated proto3-canonical serde.
- Query-string helpers `split_query` and `parse_query`.
- Serving adapters `serve_http`, `serve_http_fn`, and `RestService`, bridging
  generated transcoders to the `http`/`http-body` ecosystem. `RestService`
  implements both `tower::Service` (feature `tower`) and `layered::Service`
  (feature `layered`).
- Runnable examples covering Tower, Axum, direct transcoding, streaming,
  OpenAPI generation, custom handlers, and gRPC-stack bridges.

- 🔧 Maintenance

  - Now requires `0.3.6` of `layered`

- ✨ Features

  - add REST transcoding for gRPC services ([#600](https://github.com/microsoft/oxidizer/pull/600))

- 🐛 Bug Fixes

  - correct transcoder edge cases and harden responses ([#603](https://github.com/microsoft/oxidizer/pull/603))
