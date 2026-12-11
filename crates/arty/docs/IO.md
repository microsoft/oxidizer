# I/O

Arty hosts I/O drivers supplied by other crates rather than providing network
or file I/O itself. Each driver processes the requests owned by one Arty
worker. An I/O context connects application-facing library code to that driver.

Call `Context::io()` to obtain the worker's `arty::io::Io`, then pass that value
to an I/O library's endpoint builder. The library calls `Io::context`
internally and exposes its endpoint or client instead of the concrete context.
Additional application dependencies, such as a `bytesbuf` memory provider, can
remain private to the builder. The builder supplies an options provider that
returns either the context options or a boxed error implementing
`Error + Send + Sync`.

Arty gives each context type one initialization attempt per runtime. The first
request owns that attempt and runs its options provider. Successful
initialization fixes the options used by every worker, and each worker creates
its local driver when it first requests that context. Later requests for a
ready context reuse it without invoking their providers.

If the first provider returns an error, `Io::context` preserves that error as
the source of the returned `Error`. That failed attempt exhausts initialization
for the context type. Concurrent waiters and subsequent callers receive
`"I/O context initialization already failed"` without invoking their providers.
The runtime remains usable, and the failed context type never claims the
primary driver role.

Initialization is also exhausted if the options provider or the context
constructor panics, and the failed context type does not claim the primary
driver role. The panic still follows the normal path described in
[panic handling](PANICS.md). In particular, an uncaught async-task panic uses
the runtime's panic policy, while a panic during a lookup from a non-worker
thread stops the assigned worker and the runtime.

While an options provider runs, nested access may reuse a driver that is
already ready on the same worker. A nested lookup that needs to initialize
another driver returns an error instead, which prevents deadlocks and recursive
worker initialization.

The first successfully initialized context type receives the primary driver
role and may wait for I/O. Later context types receive secondary roles and must
not wait. Each worker runs its secondary drivers before its primary driver.

A cloned `Context` or `Io` retains its worker assignment. `ThreadAware`
relocation can assign it to another worker in the same runtime. A thread
outside an Arty worker, including a Tokio task, can call `Io::context`; Arty
dispatches the request to the assigned worker and waits for its response.
Arty rejects access from a different Arty worker because two workers could
otherwise wait for each other indefinitely.

Driver construction or execution failures stop the runtime. When driver
construction fails, `Io::context` returns the driver error. Calls made from
non-worker threads do not receive the original panic payload when an options
provider or context constructor panics; the affected worker and runtime stop,
and the caller receives an error. This path does not invoke `TaskPanic`.

The [I/O example](../examples/arty_io.rs) uses `RuntimeControl::workers` and
`Scheduler::spawn_at` to access one context type on every worker.

During shutdown, Arty cancels a worker's tasks before shutting down its
drivers. It attempts every driver that started, even when another driver's
shutdown fails. `Runtime::stop` does not report driver shutdown errors. If a
thread detaches its async worker, Arty follows the same shutdown sequence for
that worker without affecting drivers on other workers.

For synchronous I/O without an Arty driver, use `Scheduler::spawn_blocking`.
The default `ThreadPool` runs the function on a separate thread, so the function
does not block an async worker. A custom `Pool` decides which thread runs the
function. If the pool runs it on the calling thread, it blocks that async worker.
