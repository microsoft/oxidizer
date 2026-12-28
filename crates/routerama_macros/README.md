<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/routerama_macros/logo.png" alt="Routerama Macros Logo" width="96">

# Routerama Macros

[![crate.io](https://img.shields.io/crates/v/routerama_macros.svg)](https://crates.io/crates/routerama_macros)
[![docs.rs](https://docs.rs/routerama_macros/badge.svg)](https://docs.rs/routerama_macros)
[![MSRV](https://img.shields.io/crates/msrv/routerama_macros)](https://crates.io/crates/routerama_macros)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Procedural macros for [`routerama`][__link0].

Import these macros through the [`routerama`][__link1]
facade crate rather than depending on `routerama_macros` directly:

* `routerama::resolver` — generates route resolvers for path enums
  ([checked examples][__link2]).
* `routerama::query::FromQuery` and `routerama::query::ToQuery` — derive
  query-string decoding and encoding when the `query` feature is enabled
  ([checked examples][__link3]).


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/routerama_macros">source code</a>.
</sub>

 [__link0]: https://docs.rs/routerama
 [__link1]: https://docs.rs/routerama
 [__link2]: https://docs.rs/routerama/latest/routerama/attr.resolver.html
 [__link3]: https://docs.rs/routerama/latest/routerama/query/index.html
