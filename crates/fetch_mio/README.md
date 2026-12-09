<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Fetch Mio Logo" width="96">

# Fetch Mio

[![crate.io](https://img.shields.io/crates/v/fetch_mio.svg)](https://crates.io/crates/fetch_mio)
[![docs.rs](https://docs.rs/fetch_mio/badge.svg)](https://docs.rs/fetch_mio)
[![MSRV](https://img.shields.io/crates/msrv/fetch_mio)](https://crates.io/crates/fetch_mio)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Arty Mio connector for [`fetch_hyper`][__link0].

[`MioConnector`][__link1] resolves HTTP and HTTPS endpoint addresses and opens
nonblocking TCP streams through [`arty_mio`][__link2]. The result is a raw TCP stream.
This crate does not create an already-secured HTTPS connection.
[`MioStream`][__link3] implements [`fetch_hyper::HyperIo`][__link4].

Construct and use one connector on each Arty worker that needs a connector.
Existing streams keep their original registration. The connector is
cloneable for Hyper, but it does not implement `ThreadAware`.

The connector can request receive and send buffer sizes and `TCP_NODELAY`.
Unset options leave the choice to the operating system.

```rust
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use fetch_mio::{MioConnector, MioConnectorOptions};

fn worker_connector(context: &Context) -> MioConnector {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    MioConnector::new(
        io,
        context.scheduler().clone(),
        context.clock().clone(),
        MioConnectorOptions::default(),
    )
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbFpt-V-tfsP4bxbgbTAQiusobTwjADI-QEHkbqxQlUsWr1J1hZIOCaGFydHlfbWlvZTAuMS4wgmtmZXRjaF9oeXBlcmYwLjEzLjCCaWZldGNoX21pb2UwLjEuMA
 [__link0]: https://crates.io/crates/fetch_hyper/0.13.0
 [__link1]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link2]: https://crates.io/crates/arty_mio/0.1.0
 [__link3]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link4]: https://docs.rs/fetch_hyper/0.13.0/fetch_hyper/?search=HyperIo
