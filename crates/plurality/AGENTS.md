# AI Agents Guidelines for `plurality`

Code in this crate follows the Microsoft Rust Guidelines and the workspace-wide
instructions.

## Preserve parallel families

Plurality makes these core choices independently:

- typed geometry versus runtime-routed layout geometry;
- atomic bookkeeping versus thread-confined local bookkeeping.

The atomic and local families intentionally share pool body, geometry, layout,
and router machinery. Read [`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md)
before changing the pool body or either wrapper family. Apply its
parallel-family parity matrix to every relevant counterpart.

When an API or invariant changes, update the atomic and local counterparts,
their handle and builder surfaces, rustdoc examples, contract tests, allocation
tracking, benchmarks, and implementation documents in the same change. Do not
duplicate machinery merely to make the wrappers diverge. `Arc` and cross-thread
reclamation have no `Local*` counterpart.

