# Changelog

## [0.3.0] - 2026-12-09

- Breaking: Add client HTTP telemetry (`TelemetryLayer<Client>`, `Client`), split `Server` role configuration, and move `MediaTypeError` to `media_types`.
- Breaking: Public APIs expose types from `bytesbuf`, `http_extensions`, `seismograph`, and `templated_uri`, which release incompatible versions.
- Delegate `url.full` redaction to `templated_uri` and use `observed` histogram boundaries.
- Update the local requirement for `bytesbuf` from `^0.15.0` to `^0.16.0`.
- Update the local requirement for `data_privacy` from `^0.13.3` to `^0.13.4`.
- Update the local requirement for `http_extensions` from `^0.16.0` to `^0.17.0`.
- Update the local requirement for `http_headers` from `^0.1.3` to `^0.1.4`.
- Update the local requirement for `layered` from `^0.3.10` to `^0.3.11`.
- Update the local requirement for `observed` from `^0.31.0` to `^0.32.0`.
- Update the local requirement for `routerama` from `^0.3.2` to `^0.3.3`.
- Update the local requirement for `templated_uri` from `^0.7.2` to `^0.8.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.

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
