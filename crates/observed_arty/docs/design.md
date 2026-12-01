# Observed Arty integration design

The `observed_arty` crate adds opt-in Observed enrichment transfer to Arty
async tasks. Enrichment is context attached to events, such as a request ID.

Call `ObservedExt::enable_observed` on a runtime builder or a live runtime.
Builder registration covers tasks submitted after the runtime starts. Live
registration covers tasks that a worker submits after that worker processes
the registration.

The adapter captures enrichment from the thread that submits a covered task.
It makes the captured context active during each poll and restores the worker's
previous context after the poll. Captured context appears before context added
inside the task.

Blocking functions submitted through `spawn_blocking` remain outside this
integration. They do not carry enrichment through `ObservedExt`.

Users can pass `ObservedOptions`, an owned `Sink`, or a shared `&Sink` to
`enable_observed`. The public API keeps future adapter configuration separate
from Arty's private worker-relocation data.
