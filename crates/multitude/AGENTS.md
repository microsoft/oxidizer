# Multitude maintainer guidance

`Arena` and `LocalArena` form parallel API families. Read the parallel-family
architecture and maintenance checklist in
[`docs/IMPLEMENTATION.md`](docs/IMPLEMENTATION.md) before changing either
family. Keep shared and local constructors, conversions, traits, feature gates,
tests, and documentation in sync.

Preserve these invariants:

- `Local*` types use no crate-owned atomics and remain neither `Send` nor
  `Sync`.
- Feature-gated doctests use the hidden shims in
  `docs/feature-gated-doctests.md`.
- A bug fix or API addition applies to both families unless
  `docs/IMPLEMENTATION.md` documents an intentional exclusion.
- Keep shared chunk machinery generic without allowing a `Local*` handle to
  adopt shared chunk state, or the reverse.
