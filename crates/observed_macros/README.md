<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_macros/logo.png" alt="Observed Macros Logo" width="96">

# Observed Macros

[![crate.io](https://img.shields.io/crates/v/observed_macros.svg)](https://crates.io/crates/observed_macros)
[![docs.rs](https://docs.rs/observed_macros/badge.svg)](https://docs.rs/observed_macros)
[![MSRV](https://img.shields.io/crates/msrv/observed_macros)](https://crates.io/crates/observed_macros)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Procedural macros for the `observed` crate.

This crate provides:

* `#[event(...)]` - generate `VisitFields` and `Event` trait impls for a struct
* `#[derive(Enrichment)]` - generate an `Enrichment` trait impl for a struct

**Do not depend on this crate directly.** Use the re-exports from `observed` instead.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_macros">source code</a>.
</sub>

