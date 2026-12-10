# I/O

Arty runs I/O drivers from other crates. It has no built-in network or file
I/O. A driver processes the I/O requests of one worker. An I/O context gives
your code access to the I/O library.

Use `Context::io()` to get the `arty::io::Io` of a worker, and pass it to the endpoint
builder of an I/O library. The library gets its context with `Io::context`, so application
code does not keep or pass the concrete I/O context. A library that needs more services, for
example a bytesbuf memory provider, accepts them through its builder, for example as an
`OpaqueMemory` value, and keeps the type of its context options private. The
library passes `Io::context` a function named `options_provider` that creates
those options. The provider returns `Ok(options)` or a boxed error that
implements `Error + Send + Sync`.

Arty creates each context type once per runtime. Each worker creates its own
driver the first time that worker requests the context. Requesting a
context on one worker does not create drivers on every worker.
Arty calls the options provider when it attempts to initialize the context.
The first successful initialization determines the context's options. Arty
skips the provider when it reuses an initialized context.
If the provider returns an error, `Io::context` returns that error as its
source. The runtime stays healthy, the context does not claim a primary role,
and a later call can run its provider and retry initialization.
While Arty runs the options provider, a nested context lookup can reuse a
driver that is ready on that worker. A lookup that must initialize another
driver returns an error.

The driver of the first context type registered in the runtime is primary and
can wait for I/O. Drivers of later context types are secondary and must not
wait for I/O. A worker runs its secondary drivers before its primary driver.

A clone of a `Context` or `Io` value keeps its worker assignment. When Arty
passes the value to another worker in the same runtime, `ThreadAware` updates
it for that worker. A thread outside Arty, for example a Tokio task, can call
`Io::context`. Arty sends the request to the assigned worker and waits for the
response. Arty rejects context access from a different Arty async worker, in
the same or another runtime. Otherwise, two workers can wait for each other and
never finish.
If the options provider panics on that worker, Arty stops the worker. A call
from a thread that does not run an Arty worker receives an `Err`, not the
provider's original panic value. This path does not invoke `TaskPanic`.

If creating or running a driver fails, Arty stops the runtime. If creating a
driver fails, `Io::context` returns the driver error.

The [I/O example](../examples/arty_io.rs) uses `RuntimeControl::workers` and
`Scheduler::spawn_at` to access one context type on every worker.

During shutdown, Arty cancels the tasks of a worker before it shuts down its
drivers. It attempts every driver that started, even if one shutdown fails.
`Runtime::stop` does not return driver shutdown errors. When a thread detaches
its async worker, Arty shuts down the drivers of that worker in the same way.
The drivers of other workers continue.

For synchronous I/O without an Arty driver, use `Scheduler::spawn_blocking`.
The default `ThreadPool` runs the function on a separate thread, so the function
does not block an async worker. A custom `Pool` decides which thread runs the
function. If the pool runs it on the calling thread, it blocks that async worker.
