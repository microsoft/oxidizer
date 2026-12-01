# Deferred work

## Reuse restoration storage for repeated task polls

Replace the per-poll restoration guard storage with reusable storage when
Observed exposes a sound API that can own that state.

Completion means repeated polls reuse restoration storage without changing the
task observer's capture, thread-affinity, restoration, or panic behavior.

Context: https://github.com/microsoft/oxidizer/pull/1008#discussion_r4683008242
