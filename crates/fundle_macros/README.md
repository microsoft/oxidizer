<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fundle_macros/logo.png" alt="Fundle Macros Logo" width="96">

# Fundle Macros

[![crate.io](https://img.shields.io/crates/v/fundle_macros.svg)](https://crates.io/crates/fundle_macros)
[![docs.rs](https://docs.rs/fundle_macros/badge.svg)](https://docs.rs/fundle_macros)
[![MSRV](https://img.shields.io/crates/msrv/fundle_macros)](https://crates.io/crates/fundle_macros)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Macros to support the [`fundle`][__link0] crate.

## Macros

### `#[bundle]`

Transforms structs into type-safe builders with dependency injection support.

See the [`fundle` bundle example][__link1]
for a runnable consumer example.

Generates builder methods and a select macro for dependency access.

### `#[deps]`

Creates dependency parameter structs with automatic `From<T>` implementations.

See the [`fundle` dependency example][__link2]
for a runnable consumer example.

Generates `From<T>` where `T: AsRef<Logger> + AsRef<Database>`.

### `#[newtype]`

Creates newtype wrappers with automatic trait implementations.

See the [`fundle` newtype example][__link3]
for a runnable consumer example.

Generates `Clone`, `From<T: AsRef<Logger>>`, `Deref`, and `DerefMut`.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fundle_macros">source code</a>.
</sub>

 [__link0]: https://docs.rs/fundle
 [__link1]: https://docs.rs/fundle/latest/fundle/#bundle
 [__link2]: https://docs.rs/fundle/latest/fundle/#dependencies
 [__link3]: https://docs.rs/fundle/latest/fundle/#newtypes
