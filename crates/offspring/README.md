<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Offspring Logo" width="96">

# Offspring

[![crate.io](https://img.shields.io/crates/v/offspring.svg)](https://crates.io/crates/offspring)
[![docs.rs](https://docs.rs/offspring/badge.svg)](https://docs.rs/offspring)
[![MSRV](https://img.shields.io/crates/msrv/offspring)](https://crates.io/crates/offspring)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Child processes that stay contained, bounded, cancellable, and testable.

Offspring runs child processes for build tools, command-line tools, and
services. It solves the problems that each program that starts processes
meets:

* **The whole tree stops.** Each child runs in a new process tree container:
  a job object on Windows and a process group on Unix. The child is in the
  container before its program runs. When the run completes, Offspring
  kills every process of the tree that is still running.
* **Output stays bounded.** Offspring reads stdout and stderr at the same
  time, so a full pipe cannot block the child. Each stream keeps its first
  and last bytes within a [`CaptureLimit`][__link0].
* **Timeouts and cancellation.** A [`Command`][__link1] can have a timeout and a
  [`CancelToken`][__link2]. Offspring then asks the tree to stop, waits for a grace
  period, and kills the tree.
* **Predictable programs.** Offspring resolves a bare program name in the
  `PATH` of the child before the spawn. On Windows, it does not search the
  directory of the running executable, and it finds `.cmd` and `.bat`
  scripts only if you allow them.
* **Explicit environment.** The child gets a complete environment that you
  control. Messages never show environment values, stdin bytes, or
  secret arguments.
* **Clear errors.** An [`ErrorKind`][__link3] tells a missing program from a missing
  working directory, a failed spawn, a timeout, and a non-zero exit.
* **Testable.** With the `test-util` feature, `FakeLauncher` replaces the
  operating system in tests, with scripted responses and fake time.

## Examples

Run a program, stop it after 30 seconds, and fail on a non-zero exit:

```rust
use std::time::Duration;

use offspring::Launcher;

let output = Launcher::new()
    .cmd("git")
    .args(["status", "--porcelain"])
    .current_dir("/repo")
    .timeout(Duration::from_secs(30))
    .run()?
    .ensure_success()?;
println!("{}", output.stdout().to_string_lossy());
```

Send a secret on stdin instead of in an argument, and give the child only
the variables that it needs. A [`Command`][__link4] built apart from the launcher
runs with [`Launcher::run`][__link5]:

```rust
use offspring::{Command, Launcher, Stdin};

let command = Command::new("cargo")
    .args(["login", "--registry", "internal"])
    .env_clear()
    .env_inherit("PATH")
    .env_inherit("CARGO_HOME")
    .stdin(Stdin::bytes(token));
Launcher::new().run(&command)?.ensure_success()?;
```

## Testing

Accept a [`Launcher`][__link6] in the code that runs commands. In tests, enable the
`test-util` feature and pass `Launcher::fake`. See `FakeLauncher` for an
example.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/offspring">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbxAOeGTDHSGcbdBSDAoRSR_YbMjnMRkH6nscbbjzExf9nvu9hZIGCaW9mZnNwcmluZ2UwLjEuMA
 [__link0]: https://docs.rs/offspring/0.1.0/offspring/?search=CaptureLimit
 [__link1]: https://docs.rs/offspring/0.1.0/offspring/?search=Command
 [__link2]: https://docs.rs/offspring/0.1.0/offspring/?search=CancelToken
 [__link3]: https://docs.rs/offspring/0.1.0/offspring/?search=ErrorKind
 [__link4]: https://docs.rs/offspring/0.1.0/offspring/?search=Command
 [__link5]: https://docs.rs/offspring/0.1.0/offspring/?search=Launcher::run
 [__link6]: https://docs.rs/offspring/0.1.0/offspring/?search=Launcher
