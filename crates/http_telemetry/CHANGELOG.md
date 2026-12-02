# Changelog

## [0.3.0] - 2026-12-02

- Use shared memory fixtures in body-logging regression tests without changing telemetry behavior.
- Breaking: Use Observed 0.32 types with the public API.
- Breaking: Update explicit server layer types from `TelemetryLayer` to `TelemetryLayer<Server>`. `Telemetry::server` remains the construction method.
- Add `Telemetry::client` for outgoing request events, total-duration layers, and optional body logging.
- Record HTTP duration histogram boundaries through Observed metric descriptions.
- Breaking: Update crates that exchange types from `bytesbuf` and `http_extensions` together. This release uses incompatible dependency versions.
- Extend event-interest and body-inspection tests and document an equivalent mutation without changing production behavior.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `http_extensions` from `^0.16.0` to `^0.17.0`.
- Update the local requirement for `http_headers` from `^0.1.3` to `^0.1.4`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Update the local requirement for `observed` from `^0.31.0` to `^0.32.0`.
- Use published `ohno` `^0.5.4` instead of local `^0.5.5`.
- Update the local requirement for `routerama` from `^0.3.2` to `^0.3.3`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.7.3`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.10.1`.

## [0.2.0] - 2026-11-24

- Breaking: Remove the body-builder argument from the server telemetry constructor.
- Add route templates, classified parameters and headers, and bounded request or response body logging.
- Update the local requirement for `bytesbuf` from `^0.14.0` to `^0.15.0`.
- Update the local requirement for `data_privacy` from `^0.13.2` to `^0.13.3`.
- Update the local requirement for `http_extensions` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `http_headers` from `^0.1.2` to `^0.1.3`.
- Update the local requirement for `layered` from `^0.3.9` to `^0.3.10`.
- Update the local requirement for `observed` from `^0.30.1` to `^0.31.0`.
- Update the local requirement for `ohno` from `^0.5.4` to `^0.5.5`.
- Update the local requirement for `routerama` from `^0.3.1` to `^0.3.2`.
- Update the local requirement for `templated_uri` from `^0.7.1` to `^0.7.2`.
- Update the local requirement for `tick` from `^0.9.1` to `^0.10.0`.
