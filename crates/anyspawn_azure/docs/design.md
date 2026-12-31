# Azure runtime adapter

`anyspawn_azure` lets the Azure SDK run on the application's runtime. `Runtime`
implements `azure_core::async_runtime::AsyncRuntime`: it spawns tasks with an
`anyspawn::Spawner` and sleeps with a `tick::Clock`.

With the `azure-identity` feature, `Runtime` also implements
`azure_identity::Executor`. Developer credentials, such as the Azure CLI
credential, use it to run their commands.

## Running a credential command

A command runs on the blocking pool of the spawner, not on an async worker.
The caller sees one of three results:

- The command exits, and its complete stdout and stderr were read. `run`
  returns the exit status and both streams. A failing exit status is not an
  error: the credential reads it.
- The command cannot start, or offspring cannot supervise it after the start
  (start the stream readers, wait for the command or stop its process tree).
  `run` returns an I/O error, so the command can already have run. A program
  that is not found is `NotFound`; other errors keep the kind of their I/O
  error source, or are `Other` without one.
- A stream was not read to its end, or it is longer than 16 MiB. `run` returns
  an `Other` error and discards the partial output, because a truncated token
  response must not be parsed as a valid one.

Each command runs in its own process tree container. When the command exits,
the processes still in the container stop. When the caller drops the future of
`run` before the command exits, the container is cancelled too. A process that
left the container keeps running. No timeout applies.

The program is looked up by the rules of
[offspring](https://github.com/microsoft/oxidizer/blob/main/crates/offspring/docs/DESIGN.md),
not those of `std::process::Command`. Error messages do not show the
arguments, because they can hold credential details such as a tenant.
