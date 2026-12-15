# Panic hooks

With `panic = "unwind"`, Arty can catch panics from these user operations:

- A task factory call, which creates the future of an async task.
- An async task poll.
- A blocking function call, on any thread that runs the function. For
  example, a custom pool can call `BlockingTask::run` inside
  `Pool::execute_blocking`.

An `Io::context` request from a thread outside Arty uses another boundary: the
assigned worker catches the panic, the external caller receives an I/O error,
and the worker and runtime stop without using the task-panic hook.

Arty reports these panics through `JoinError` when possible. By default, an
async task panic shuts down the runtime. To keep the runtime running, register
`TaskPanic::ignore()` with `RuntimeBuilder::on`.

Shutdown is the initial response to each panic, not a hook that runs first. A
worker runs its panic hooks in the order in which it installed them. The last
hook that sets a response decides whether the runtime stops. A callback that
only reads the panic payload does not change the response. If a callback
returns an error, the later hooks do not run, and the runtime stops with that
error.

Each worker installs builder hooks in registration order. For example,
`.on(TaskPanic::shutdown()).on(TaskPanic::ignore())` keeps the runtime running,
and the reverse order selects shutdown. When a worker calls `RuntimeControl::on`
for its own runtime, it installs the hook locally and queues it for the other
workers. So workers can install the same hooks in different orders.

A blocking function panic does not create a `TaskPanic` event or stop the
runtime. Its join handle still returns the original panic payload.

An I/O options provider or context constructor can panic while an Arty worker
initializes a context. The panic prevents Arty from trying to initialize that
context type again, and that context type does not claim the primary driver
role. A later request fails without running another options provider. This
state does not suppress the panic or promise that the runtime remains
available.

When `Io::context` runs directly on the assigned Arty worker, the panic
propagates. If it escapes an async task, normal `TaskPanic` handling applies.
A context request from a thread that is not an Arty worker receives an error
instead of the original panic payload, and Arty stops the assigned worker and
the runtime. That dispatched path is not an async task panic and does not use
the `TaskPanic` hook.

In contrast, an options provider error is an ordinary non-fatal result. The
failure is permanent for that context type, so Arty will not try to create it
again. The unavailable context type does not claim the primary role, and the
runtime continues serving other context types. Later requests for the failed
context type fail without running another options provider.

`JoinError::is_panic()` identifies the task that panicked, and
`JoinError::into_panic()` returns its original panic payload.

For a task that shutdown cancels or rejects, `JoinError::shutdown_cause()`
identifies two causes through `arty::runtime::ShutdownCause`. `Requested` means
that shutdown started without an error. `Panic` means that a contained task
panic started shutdown. The method returns `None` for other runtime failures,
for which `JoinError::is_shutdown()` still returns `true`. It also returns
`None` for a direct task panic or an invalid destination. The first shutdown
cause remains authoritative. Later failures do not replace it.

Requested shutdown has no error source. After an abnormal shutdown,
`std::error::Error::source()` on the join error keeps the failure. If another
task panic started the shutdown, the `Display` output of that source includes
the original string panic payload. Other panic payloads show the diagnostic
`non-string panic payload`.

Do not rely on Arty to recover from panics in cleanup or notification code,
including destructors, custom wakers, and task-completion notifications. Arty
does not repair state marked unusable after a panic or recover from broken
internal assumptions or unsafe-code contract violations.

Arty can catch some of these panics to stay memory-safe. But callers cannot
rely on continued operation or complete cleanup. The process can terminate
before cleanup finishes, resources can remain allocated, and affected tasks and
runtime operations can stop making progress. Arty remains memory-safe under all
panic conditions.
