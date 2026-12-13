<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Coseva Unsafe Logo" width="96">

# Coseva Unsafe

[![crate.io](https://img.shields.io/crates/v/coseva_unsafe.svg)](https://crates.io/crates/coseva_unsafe)
[![docs.rs](https://docs.rs/coseva_unsafe/badge.svg)](https://docs.rs/coseva_unsafe)
[![MSRV](https://img.shields.io/crates/msrv/coseva_unsafe)](https://crates.io/crates/coseva_unsafe)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Internal implementation details for the [`coseva`][__link0] crate.

Do not depend on this crate directly. Use [`coseva`][__link1] instead.

The `private-test-util` feature lets tests temporarily mask selected x86 CPU
features when `coseva` chooses an implementation on the current thread. It
requires `std`.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/coseva_unsafe">source code</a>.
</sub>

 [__link0]: https://docs.rs/coseva
 [__link1]: https://docs.rs/coseva
