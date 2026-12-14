# Changelog

## [0.2.0] - 2026-12-09

- Breaking: Remove `http::readiness_tower::service` and replace it with `http::readiness_tower::Builder` and `ReadinessService`.
- Add the `tcp-readiness-tokio` Cargo feature with `tcp::readiness_tokio::Builder`.
- Update the local requirement for `process_health` from `^0.1.0` to `^0.2.0`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.
