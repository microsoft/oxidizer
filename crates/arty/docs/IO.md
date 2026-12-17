# I/O

Arty hosts I/O drivers supplied by other crates rather than providing network
or file I/O itself. Each driver processes the requests owned by one Arty
worker. An I/O context connects application-facing library code to that driver.

Call `Context::io()` to obtain the worker's `arty::io::Io`, then pass that value
to an I/O library's endpoint builder. The library calls `Io::context`
internally, receiving a runtime-bound `arty::io::ContextHandle<C>`, and exposes
its endpoint or client instead of the concrete context. Additional application
dependencies, such as a `bytesbuf` memory provider, can remain private to the
builder. The builder supplies an options provider that returns either the
context options or a boxed error implementing `Error + Send + Sync`.

Each context type has at most one initialization attempt in a runtime. The
request that starts that attempt runs its options provider. Successful
initialization fixes the options used by every worker, and each worker creates
its local driver when it first requests that context or when a
`ContextHandle<C>` relocates onto that worker. Later requests for a ready
context reuse it without running their options providers.

## Relocating I/O contexts across workers

Because Arty initializes drivers lazily per worker, storing a bare `C` inside a
`ThreadAware` endpoint is not sufficient on its own: relocating a bare `C` onto
a worker that has not yet requested `C` does not create a driver on that worker.

`Io::context` returns `ContextHandle<C>` to solve this directly. `ContextHandle<C>`
dereferences to `C` for normal I/O operations and retains its `Io` handle. I/O
libraries should store `ContextHandle<C>` as a field of their `ThreadAware`
endpoints and clients (deriving or delegating `ThreadAware::relocate`). When a
task or endpoint containing `ContextHandle<C>` relocates to another worker in
the same runtime:

- If relocation runs on the destination worker (the standard Arty task delivery
  path), `ContextHandle<C>` reuses the destination worker's driver if it is
  already installed, or lazily creates and installs it using the already-registered
  runtime options, and updates its inner `C` to the destination worker's context.
- If relocation runs on a thread other than the destination worker,
  `ContextHandle<C>` dispatches the initialization to the destination worker and
  waits for the destination context. Do not relocate a `ContextHandle<C>` to
  another worker while running on a different Arty worker; move it through Arty
  task scheduling so relocation executes on the destination worker.
- If driver creation fails on the destination worker, Arty treats the failure as
  fatal and shuts down the runtime, matching `Io::context`.
- If relocation targets a thread outside the owning runtime, `ContextHandle<C>`
  leaves its inner `C` unchanged without creating a driver in the original
  runtime.

Application callers do not interact with `ContextHandle<C>` directly: they move
the library's `ThreadAware` endpoint or client across workers (for example via
`Scheduler::spawn_anywhere` or `Scheduler::spawn_at`), and Arty's relocation
machinery ensures the destination worker's driver is ready automatically. Call
`ContextHandle::into_inner` only when you intentionally want to detach the bare
`C` from automatic runtime driver initialization on relocation.

The first context type whose shared context is successfully published as ready
receives the primary driver role and may wait for I/O. Starting initialization
does not reserve the role. Publication happens before Arty creates a
worker-local driver. Later context types receive secondary roles and must not
wait. Each worker runs its secondary drivers before its primary driver.

If the options provider returns an error, `Io::context` keeps that error
as the source of the returned `Error`. This failure is non-fatal for the
runtime. It means that the I/O driver is unavailable, for example because
required hardware or device drivers are missing. Arty makes that context type
unavailable for the lifetime of the same runtime and does not retry
initialization. While the runtime remains healthy, concurrent waiters and
later callers receive an unavailable-context error without running their
options providers. Driver creation failures wake blocked
context-initialization waiters and take precedence over unavailability when
observed. Later calls can encounter
runtime failure or shutdown before they reach the context lookup. The runtime
remains available after the provider error for other tasks and other I/O
context types, and the unavailable type never claims the primary driver role.

If the options provider or context constructor panics, Arty also will not try
to initialize that context type again, and the context type does not claim the
primary driver role. The panic still follows the normal path described in
[panic handling](PANICS.md). In particular, an uncaught async-task panic uses
the runtime's panic policy, while a panic during a context request from a
non-worker thread stops the assigned worker and the runtime.

While an options provider runs, nested access may reuse a driver that is
already ready on the same worker. It can also observe an unavailable
context type without stopping the runtime. A nested context request that needs
to initialize another driver returns an error and requests runtime shutdown,
which prevents deadlocks and recursive worker initialization.

A cloned `Context` or `Io` inherits the source handle's current worker
assignment when it is created. `ThreadAware` relocation updates that assignment
when the clone moves to another worker in the same runtime. A thread outside an
Arty worker, including a Tokio task, can call `Io::context`; Arty dispatches
the request to the assigned worker and waits for its response. Arty rejects
access from a different Arty worker because two workers could otherwise wait
for each other indefinitely.

Once options are provided, the runtime has committed to supplying that I/O
service. Driver creation failure or driver operation failure is therefore
fatal: the promised service has failed, so Arty stops the runtime because it
cannot reliably continue servicing user tasks. When driver creation fails,
`Io::context` returns the driver error. Calls made from non-worker threads do
not receive the original panic payload when an options provider or context
constructor panics; the affected worker and runtime stop, and the caller
receives an error. This path does not invoke `TaskPanic`.

The [I/O example](../examples/arty_io.rs) uses `RuntimeControl::workers` and
`Scheduler::spawn_at` to access one context type on every worker.

During shutdown, Arty cancels a worker's tasks before shutting down its
drivers. If a driver returns a shutdown error, Arty continues shutting down the
remaining drivers. If a driver or diagnostic panics during shutdown, remaining
drivers might not be shut down. `Runtime::stop` does not report driver shutdown
errors. If a thread detaches its async worker, Arty follows the same shutdown
sequence for that worker without affecting drivers on other workers.

For synchronous I/O without an Arty driver, use `Scheduler::spawn_blocking`.
The default `ThreadPool` runs the function on a separate thread, so the function
does not block an async worker. A custom `Pool` decides which thread runs the
function. If the pool runs it on the calling thread, it blocks that async worker.
