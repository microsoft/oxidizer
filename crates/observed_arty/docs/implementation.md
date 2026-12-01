# Observed Arty implementation

The adapter connects a public runtime extension to Arty task-spawn hooks. The
public extension accepts an `ObservedOptions`, an owned `Sink`, or a borrowed
`Sink`. Hook registration and worker callback payloads remain private.

The hook captures the submitting thread's `Transfer` for each task. Arty moves
the transfer to the target worker and constructs the observer there. The
observer creates a `TransferGuard` only for one active poll and drops it when
the poll ends. This boundary keeps the guard thread-affine and restores the
worker's previous enrichment before another task runs.

Each poll currently creates the restoration guard from the task's retained
transfer. Reusable restoration storage remains deferred because it would add
new storage and state-reuse rules to an interface that does not yet need them.
The adapter accepts the measured per-poll cost until profiling shows a
concrete need for that optimization.

See the [crate documentation](../src/lib.rs) for user-facing configuration and
scope.
