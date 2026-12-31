# Offspring agent guidance

Read `docs/DESIGN.md` before you change this crate. It states the contract that
callers depend on and the reasons for each decision.

## Scope

- Offspring runs child processes for build tools, CLIs, and services. It owns
  containment, timeouts, cancellation, bounded output capture, program
  resolution, the environment policy, and errors.
- Keep features that are specific to one tool out of this crate. Examples are
  URL checks for a CLI, git argument builders, and `cargo` flag handling. Put
  them in the crate that uses them.
- Do not add a shell mode. Offspring passes arguments directly to the program.

## Platform layer

- All OS access goes through the private `Platform` and `Process` traits in
  `src/platform.rs`. The supervisor in `src/supervisor.rs` must not call
  `std::process`, `std::env`, `std::fs`, or `std::thread::sleep` directly.
- `src/native.rs` is the only module that touches real processes. Keep it thin.
  It translates the platform traits to `process-wrap`, `nix`, and the standard
  library. Put every decision (timeouts, ordering, limits, error kinds) in
  portable code that the fake platform can drive. Lifecycle decisions for one
  process (when to poll, kill, and reap the main child) belong in
  `src/contained.rs`, which unit tests drive with a scripted container.
- `Process::try_wait` reports the exit of the main child only. On Unix, do not
  reap the main child before the final kill of its group. See "Containment" in
  `docs/DESIGN.md`.
- `src/native.rs` is excluded from coverage because each host runs only its own
  platform branches, and its error branches need a host that fails. Do not move
  logic into it to avoid tests.
- Do not add `unsafe` code. If a new OS feature needs `unsafe`, propose it in
  `docs/DESIGN.md` first.

## Behavior rules

- A child must never run outside its process tree container. If containment
  fails, the spawn fails.
- When the main child exits, kill the rest of its tree before the result
  returns. Long-lived descendants are not supported in the current version.
- Captured output must stay within the configured limits at all times, not only
  after the child exits.
- Do not print secret arguments, environment values, or stdin bytes in
  `Display`, `Debug`, or error messages.
- Non-zero exit is not an error of `Launcher::run`. Callers use
  `Output::ensure_success` when a non-zero exit is a failure for them.

## Tests

- Use the project `writing-tests` skill. Tests must not spawn processes, sleep,
  read the real environment, or touch the file system, except in
  `tests/native.rs`.
- `tests/native.rs` is the one exception to the repository rule against
  spawning processes, because containing misbehaving processes is the purpose
  of this crate. It starts its own test executable as the child, with a role
  for the ignored `helper` test. Keep each case about one real misbehavior
  (hanging, flooding output, a descendant that holds a pipe open, unread
  stdin), make every helper child stop on its own, and assert on outcomes, not
  on elapsed time. Test decisions through the fake, not here.
- Use `FakeLauncher` (feature `test-util`) for public behavior tests under
  `tests/`. Use unit tests next to the code for pure helpers, such as capture
  buffers, program resolution, and environment merging.
- Time in tests comes from the `tick` clock that the fake platform controls.
  Do not assert on wall-clock time.

## Generated documentation

- Do not edit `README.md` by hand. Regenerate it with
  `just anvil-readme --fix --package offspring` after you change crate-level
  documentation.
