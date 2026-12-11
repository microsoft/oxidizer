<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Arty Tokio Logo" width="96">

# Arty Tokio

[![crate.io](https://img.shields.io/crates/v/arty_tokio.svg)](https://crates.io/crates/arty_tokio)
[![docs.rs](https://docs.rs/arty_tokio/badge.svg)](https://docs.rs/arty_tokio)
[![MSRV](https://img.shields.io/crates/msrv/arty_tokio)](https://crates.io/crates/arty_tokio)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Lets [`arty`][__link0] tasks use Tokio-based libraries.

[`TokioCompatExt`][__link1] runs each Arty worker inside the context of a Tokio runtime. Arty tasks can
then spawn Tokio tasks and use libraries that need a Tokio runtime context:

```rust
cx.control().tokio_compat().await;
// Every worker that was live during the call now runs tasks inside Tokio.
let value = tokio::spawn(async { 42 }).await?;
assert_eq!(value, 42);
```

Tokio timers need the Tokio `time` feature and an enabled time driver. Networking and I/O need
the matching Tokio features and an enabled I/O driver. Enable these drivers when you build a
Tokio runtime yourself.

Tokio tasks run on Tokio workers. They do not receive [`arty::task::Context`][__link2] or keep Arty
thread-aware state. Do not call `tokio::task::block_in_place`, `Runtime::block_on`, or
`Handle::block_on` from an Arty worker. `LocalSet` and `spawn_local` are not integrated with
Arty.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/arty_tokio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQb8bF3UKsX8aobYl52SBWntesbTwFgtHUrOdgbtQ14xc3JbPJhYvRhcoQbyArRfVcyOfobFzhr7Gzm6Wsb4YGSohCuiX4bnnmzeo5YzadhZIKCZGFydHllMC44LjCCamFydHlfdG9raW9lMC40LjA
 [__link0]: https://crates.io/crates/arty/0.8.0
 [__link1]: https://docs.rs/arty_tokio/0.4.0/arty_tokio/?search=TokioCompatExt
 [__link2]: https://docs.rs/arty/0.8.0/arty/?search=task::Context
