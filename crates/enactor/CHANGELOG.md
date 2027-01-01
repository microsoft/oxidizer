# Changelog

## [0.4.2] - 2026-12-25

- ✨ Features

  - implement ThreadAware for ActorRef and expand the docs ([#1202](https://github.com/microsoft/oxidizer/pull/1202))

- ⚡ Performance

  - skip idle timer and control queue work on receive ([#1206](https://github.com/microsoft/oxidizer/pull/1206))

- ✔️ Tasks

  - Release 2026-12-20 ([#1207](https://github.com/microsoft/oxidizer/pull/1207))

## [0.3.0] - 2026-12-17

- ⚠️ Breaking

  - apply review follow-ups and add spawn_with, on_start and supervisor events ([#1097](https://github.com/microsoft/oxidizer/pull/1097))

- 📚 Documentation

  - show each crate's own logo at the top of its README ([#1098](https://github.com/microsoft/oxidizer/pull/1098))

## [0.2.0] - 2026-12-09

- Breaking: Replace `oneshot` with `performables` in `Reply::channel()` (`OneshotReceiver`) and `Reply::send()` (`performables::Error`).
- Breaking: Public APIs expose types from `arty` and `performables`, which release incompatible versions.
- Preserve caller source locations with `#[track_caller]` when spawning and monitoring actors.
- Update the local requirement for `arty` from `^0.7.0` to `^0.8.0`.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `thread_aware` from `^0.12.3` to `^0.12.4`.
- Update the local requirement for `tick` from `^0.10.0` to `^0.11.0`.
