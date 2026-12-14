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

Arty Mio connector for the [`fetch_hyper`][__link0] transport.

[`MioConnector`][__link1] resolves HTTP and HTTPS endpoint addresses and opens
nonblocking TCP streams through [`arty_mio`][__link2]. The result is a raw TCP stream.
This crate does not create an already-secured HTTPS connection.
[`MioStream`][__link3] implements the Hyper I/O contracts consumed by `fetch_hyper`.

Construct and use one connector on each Arty worker that needs a connector.
Cloning a connector preserves its retained Mio context, so a clone does not
change the worker attachment or move existing registrations. Existing
streams keep their original registration. The connector is cloneable for
Hyper, but it does not implement `ThreadAware`, the trait for relocating a
value after a runtime moves it to another thread.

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

To issue HTTP requests, pass this connector and
`Spawner::new_arty(context.scheduler().clone())` to [`HyperTransportBuilder`][__link4],
then build the transport with the selected TLS backend.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbkvAIZEDBKaUbe8W0n0HtCewbpf84dYNlr4Ubmbd-tv4bt8NhZIKCaGFydHlfbWlvZTAuMS4wgmlmZXRjaF9taW9lMC4xLjA
 [__link0]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
 [__link1]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link2]: https://crates.io/crates/arty_mio/0.1.0
 [__link3]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link4]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html
