# Changelog

## [0.2.0] - 2026-12-09

- Breaking: Replace `oneshot` with `performables` in `Reply::channel()` (`OneshotReceiver`) and `Reply::send()` (`performables::Error`).
- Breaking: Public APIs expose types from `arty` and `performables`, which release incompatible versions.
- Preserve caller source locations with `#[track_caller]` when spawning and monitoring actors.
- Update the local requirement for `arty` from `^0.7.0` to `^0.8.0`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.
