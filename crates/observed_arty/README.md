<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Observed Arty Logo" width="96">

# Observed Arty

[![crate.io](https://img.shields.io/crates/v/observed_arty.svg)](https://crates.io/crates/observed_arty)
[![docs.rs](https://docs.rs/observed_arty/badge.svg)](https://docs.rs/observed_arty)
[![MSRV](https://img.shields.io/crates/msrv/observed_arty)](https://crates.io/crates/observed_arty)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Integrates an Observed sink with the Arty runtime.

Enrichment is context attached to events, such as a request ID.
This integration transfers that context when an Arty task moves to another
worker. See the [basic example][__link0] for a complete request-context example.

Call [`ObservedExt::enable_observed`][__link1] with an [`observed::Sink`][__link2] before you
submit a task. The integration transfers enrichment into Arty async tasks.
It captures the enrichment at submission time, restores it for each task
poll, and removes it after the poll. Blocking functions submitted through
`spawn_blocking` are not covered.

Enable the integration on a runtime builder:

```rust
use arty::runtime::Runtime;
use observed::Sink;
use observed_arty::ObservedExt as _;

let sink = Sink::builder("example").build();
let runtime = Runtime::builder().enable_observed(sink).build()?;
runtime.stop()?;
```

You can also enable the integration on a live runtime:

```rust
use arty::runtime::Runtime;
use observed::Sink;
use observed_arty::ObservedExt as _;

let runtime = Runtime::new()?;
let sink = Sink::builder("example").build();
runtime
    .scheduler()
    .block_on(async |cx| cx.control().enable_observed(sink))?;
runtime.stop()?;
```

Live registration runs immediately on the calling worker. Each other worker
enables it when that worker processes the queued registration. Until then,
tasks that worker submits do not inherit enrichment through this
integration. Configure the runtime builder when every async task must
receive the integration.

Arty runs the task-spawn callback on the submitting worker when one exists.
The integration therefore captures enrichment from the thread that submits
the async task, even if that thread is not an Arty worker.

Captured enrichment appears before enrichment added inside the task.
The integration restores the previous worker enrichment after every poll.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_arty">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbUYphzW-JjQ4b_dS-WmrLKoAbyE9WtqVP50UbhPVjlp3MK1RhZIKCaG9ic2VydmVkZjAuMzEuMIJtb2JzZXJ2ZWRfYXJ0eWUwLjEuMA
 [__link0]: https://github.com/microsoft/oxidizer/tree/main/crates/observed_arty/examples/observed_arty_basic.rs
 [__link1]: https://docs.rs/observed_arty/0.1.0/observed_arty/?search=ObservedExt::enable_observed
 [__link2]: https://docs.rs/observed/0.31.0/observed/?search=Sink
