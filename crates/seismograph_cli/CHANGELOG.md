# Changelog

## [0.7.0] - 2026-12-09

- Breaking: Gate the interactive `monitor` and `view` subcommands behind the default `monitor` Cargo feature.
- Breaking: Read and write the compact Postcard + zlib snapshot format for Seismograph `0.7`.
- Add `capture`, `list`, and `hotspot` subcommands with event source-location reporting, add the interactive `Detail` tab with async worker busy-period and executor-cycle drill-down, show `Semaphore` and `AtomicWaker` families in the monitor, and update resolved lockfile dependencies.
- Update the local requirement for `performables` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `seismograph` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `seismograph_model` from `^0.1.0` to `^0.2.0`.
- Update the local requirement for `seismograph_protocol` from `^0.4.0` to `^0.4.1`.
- Update the local requirement for `seismograph_rallocator` from `^0.6.0` to `^0.7.0`.
- Update the local requirement for `seismograph_runtime` from `^0.6.0` to `^0.7.0`.

## [0.6.0] - 2026-11-24

- Breaking: Remove the snapshot html export command.
- Read snapshot container format 10, allocator source schema 5, and runtime source schema 9.
- Add execute for callers that supply explicit process arguments.
- Add backend-aware allocator views, runtime timelines, event attribution, and offline symbols.
- Update the installed binary's resolved dependencies.
- Update the local requirement for `performables` from `^0.4.0` to `^0.5.0`.
- Update the local requirement for `seismograph` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `seismograph_protocol` from `^0.3.0` to `^0.4.0`.
- Update the local requirement for `seismograph_rallocator` from `^0.5.0` to `^0.6.0`.
- Update the local requirement for `seismograph_runtime` from `^0.5.0` to `^0.6.0`.

## [0.5.0] - 2026-11-06

- Breaking: Show bounded native task state instead of source-derived task lifetimes and
  creation stacks. Creation provenance comes only from retained creation events.
- Show missing task ages and worker collection status explicitly, including unavailable,
  busy, timed-out, failed, and truncated results.
- Show poll measurements only for their recorded observation window.
- Read allocator source schemas 3 and 4 and runtime source schema 8.
- Update the binary lockfile to match the new diagnostic sources and their dependencies.
- Update the local `performables` requirement from `0.3.1` to `0.4.0`.
- Update the local `seismograph` requirement from `0.4.0` to `0.5.0`.
- Update the local `seismograph_rallocator` requirement from `0.4.0` to `0.5.0`.
- Update the local `seismograph_runtime` requirement from `0.4.0` to `0.5.0`.

## [0.4.0] - 2026-11-02

- Breaking: Use Unix sockets or Windows named pipes instead of the former TCP/token protocol.
  Operating-system permissions control access.
- Breaking: Rebuild monitored applications and the CLI for monitor protocol version 8. Offline
  snapshot files remain compatible.
- Find accessible discovery registries, the per-user lists of monitors. Report invalid entries
  without hiding reachable applications.
- Display retained-notification activity in live views and HTML reports.
- Update the requirement for local package `performables` from `0.3.0` to `0.3.1`.
- Update the requirement for local package `seismograph` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `seismograph_protocol` from `0.2.0` to `0.3.0`.
- Update the requirement for local package `seismograph_rallocator` from `0.3.0` to `0.4.0`.
- Update the requirement for local package `seismograph_runtime` from `0.3.0` to `0.4.0`.

## [0.3.0] - 2026-10-20

- Replace the Heap view with the Native v4 allocator view and consume schema 3 allocator-state captures.
- Update local dependency requirements: performables ^0.2.0 -> 0.3.0; seismograph ^0.2.0 -> 0.3.0; seismograph_rallocator ^0.2.0 -> 0.3.0; seismograph_runtime ^0.2.0 -> 0.3.0.

## [0.2.0] - 2026-10-05

- 🔧 Maintenance

  - Now requires `0.2.0` of `performables`
  - Now requires `0.2.0` of `seismograph`
  - Now requires `0.2.0` of `seismograph_protocol`
  - Now requires `0.2.0` of `seismograph_rallocator`
  - Now requires `0.2.0` of `seismograph_runtime`

- ⚡ Performance

  - consolidate v1 and Seismograph improvements ([#764](https://github.com/microsoft/oxidizer/pull/764))
  - reduce runtime analysis duration ([#767](https://github.com/microsoft/oxidizer/pull/767))

- 🔄 Continuous Integration

  - complete cargo-anvil adoption ([#759](https://github.com/microsoft/oxidizer/pull/759))

