# Observed Arty integration implementation

The adapter implements `ObservedExt` for `RuntimeBuilder` and `RuntimeControl`.
Both implementations register a private Arty `TaskSpawn` hook. The public
`ObservedOptions` type remains independent of Arty's `ThreadAware` hook
contract.

The hook carries a private `Sink` payload. It captures a `Transfer` from the
thread that submits each covered task. Arty moves that transfer to the target
worker and creates the task observer there.

The observer keeps the captured transfer for the task lifetime. At the start
of each poll, it applies the transfer and stores the thread-bound
`TransferGuard`. At the end of the poll, it drops the guard. This restores the
worker's previous enrichment before Arty can poll another task.

The adapter uses an owned guard for each poll. That guard may allocate when the
captured context needs restoration storage. The current API keeps reusable
storage private to a later change tracked in `../TODO.md`.

The public behavior and setup examples live in the crate documentation.
