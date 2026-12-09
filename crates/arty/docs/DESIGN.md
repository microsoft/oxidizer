# Design

This document describes the parts of Arty and the rules that they follow. The
crate and module documentation describe how to use the public API.

## Separate runtimes

Each `Runtime` owns its workers and shutdown state. No single runtime is shared
by the whole process, and stopping one runtime does not stop another.
Schedulers, `JoinHandle`, and `Context` do not keep the runtime alive. The
`Runtime` value waits for workers to stop and reports runtime failures.

## Worker model

Each async worker runs its tasks on one operating-system thread. A task stays on
the worker that creates its future. Arty does not move a running task to balance
load. So a future can keep thread-local and non-`Send` state, which never has to
move between threads.

Tasks take turns when they await operations that are not ready. A task that
blocks the thread or does not give up control delays the other tasks and timers
of its worker. Other workers can continue. Separate workers control where tasks
run, but they do not protect the data of one worker from another worker. Workers
can share application data.

## Thread context

Arty stores its destructible per-thread state in one thread-local
`ThreadContext`. That context holds the executor slot, the attached worker, and
the remote factory pool. The factory pool initializes on the first remote
submission, so a thread that only spawns locally does not allocate it.
Monitoring entries for custom blocking pools stay in their own thread-local
list so their thread-exit notifications remain independent of earlier
`ThreadContext` use.

When an async worker detaches, Arty clears its slot in `ThreadContext`, so the
same operating-system thread can attach again later. While attached, the async
worker stores its scheduler, hook lists, I/O driver host, and monitoring handle
directly inside `ThreadContext`.

Arty also keeps one destructor-free `ThreadFlags` cell on each thread. It
records the attached worker kind, how many blocking functions run on the
thread, and the `ThreadPool` slot of the thread. Because `ThreadFlags` has no
destructor, worker checks stay safe during thread teardown. External threads
also read `ThreadFlags` without initializing `ThreadContext`.

An ordinary local spawn reads `ThreadContext` once and registers the task with
the worker task set. A remote submission reads `ThreadContext` at most once and
reuses the factory pool of the submitting thread when it is available.

## Threads

A thread pool creates the threads, not the runtime. The application passes a
value that implements `thread::Pool` to `RuntimeBuilder::thread_pool`. The pool
starts the threads of the async workers and runs the functions from
`spawn_blocking`. It decides how many threads exist, which processors they use,
and their names and stack sizes. The default pool, `ThreadPool`, starts one
pinned async worker for each selected processor. It runs blocking functions on a
separate set of threads.

A thread becomes an async worker when it calls `Registry::attach_worker`
on itself. Only the pool receives the registry, in `Pool::start`. The thread
runs the tasks of its worker in `Worker::run`, which returns only when runtime
shutdown reaches the worker. So after a worker starts to run, a pool cannot end
it while the runtime runs. The pool also never drops the tasks that other code
gave to that worker. Before it calls `run`, a pool can drop the `Worker`. The
worker then detaches from the runtime, and Arty cancels the tasks that the
worker already received. A pool that cannot start its threads returns a
`thread::Error` from `Pool::start`, and `RuntimeBuilder::build` then fails with
the message of that error.

The pool also chooses the worker for each task that the runtime places, that is,
each task from `spawn_anywhere` and `block_on`. The runtime has no placement
logic of its own. It passes each such task to `Pool::submit_remote` as a
`RemoteTask`, which holds the function that creates the future, not the future.
Each worker asks for its next task with `Pool::request_remote` at the start of
each cycle and again before it sleeps. So a pool can push tasks into one queue
for each worker, or keep one queue from which every worker pulls. The worker
that takes a remote task creates its future. So the future does not have to be `Send`,
and it uses the I/O drivers of that worker. When shutdown reaches a worker, the
worker asks until the pool has no more tasks for it, and cancels the tasks that
it receives. `ThreadPool` keeps one queue for each worker, fills the queues in
turn, and wakes a worker that sleeps.

The pool receives each blocking function as a `BlockingTask` in
`Pool::execute_blocking`, and decides which thread runs it and when.
`BlockingTask::worker` names the async worker that submitted the function. So a
pool can keep one queue for all workers, one for each worker, or one for each
NUMA node. A running blocking function can delay shutdown until it returns.

`Runtime::stop` waits only for the threads that drive a worker at that time.
Then the runtime drops the pool, even when tasks keep a scheduler. So handles
that tasks keep do not keep pool threads alive. A pool that owns its threads can
join them when it is dropped.

If the application registers a `ThreadPool` directly, the runtime runs the
blocking functions on its own implementation. Its threads appear in monitoring
from the start, monitoring also lists the functions in its queue, and a blocking
function that waits for another function of the same pool panics. In a pool that
the application implements, `BlockingTask::run` records the function in
monitoring, but only from inside the pool. A thread appears in monitoring when it
runs its first function, and stays there until it exits. Monitoring does not see
the queue of the pool. Arty does not detect waits in such a pool, because a wait
is safe in a pool that runs each function on the calling thread or on a new
thread.

On Linux, a new thread copies the processor affinity of the thread that creates
it. So the built-in pool resets the affinity of each of its threads to all
processors of the process. Otherwise, a pool thread that a pinned async worker
starts can use only the processor of that worker.

## Choosing workers and updating state

`RuntimeScheduler` places new tasks on a worker that the pool chooses.
`Scheduler` sends tasks to one worker. A task factory is a function that creates
a future. Factories and values sent between threads must implement the traits
that the scheduling method requires.

Relocation updates the state of a value for a selected worker, with the method
that `ThreadAware` provides. Relocation does not move a running task or change
the runtime that an Arty scheduler or context belongs to. Waiting for the result
of a task outside an Arty async worker does not relocate that result.

A waker tells a worker that a task is ready to run again. A cloned waker sends
this request to the assigned worker of the task. It does not move the task, run
it on the calling thread, or keep the task or runtime alive. After the task
completes, panics, or is cancelled, and after runtime shutdown, you can call or
clone the waker safely. The operation has no effect.

## Supporting services

The runtime has four groups of supporting services:

- Blocking pools run blocking functions outside async workers, as described in
  [Threads](#threads).
- I/O contexts provide access to I/O libraries, and their drivers process I/O
  requests. Arty creates contexts once per runtime and drivers once per worker.
  Applications pass `Io` to an I/O library. The library's builder collects its
  other dependencies and keeps the concrete context and context options inside
  its implementation.
  The [I/O guide](IO.md) describes driver roles, access rules, failures, and
  shutdown.
- Worker clocks wake tasks when their timers expire.
- Monitoring owns one Seismograph connection and runtime registration per enabled
  runtime. Runtime task state is reconstructed from retained lifecycle events.
  A task that does not emit an event after recording starts is not visible.
  Event recording is process-wide and separate from each runtime's connection.
  The [runtime API documentation](https://docs.rs/arty/latest/arty/runtime/index.html)
  describes collection and recording.

A task created while runtime-task recording is off has no spawn event. If
recording starts later, Arty records its individual polls and registers its task identity. Cancellation is recorded only after a
poll was recorded. Arty deliberately keeps the task's unmonitored executor state
empty. It does not retain a monitoring token or invent missing creation events.

Arty owns the invariants that an executor task identity matches its monitoring
token and that the token and worker come from the same runtime. Seismograph
Runtime and `arty_executor` intentionally do not check these invariants during
task transitions. A mismatch is an Arty integration defect and can attribute
events to the wrong task or runtime. Do not add runtime checks to these hot
paths. They cannot repair the integration and only add work.

## Shutdown and failure

The first shutdown request records why the runtime stops. Later requests do not
replace that reason. Shutdown rejects new tasks, cancels pending async tasks, and
discards queued blocking functions. Worker code requests shutdown without
waiting. `Runtime::stop` and dropping the `Runtime` value wait for the workers to
stop. Then the runtime closes its monitoring connection and stops its
registration. If a runtime failure caused shutdown, runtime and task errors
retain it, and `Error::source` returns it.

Arty catches panics only from the user operations that its documentation lists.
Other panics can stop progress or abort the process. See
[panic handling](PANICS.md).
