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

`fetch_mio` connects HTTP endpoints on the Arty runtime through `arty_mio` and bridges sockets to Hyper.

`arty_mio` is Arty’s Mio-based I/O subsystem implementation. It registers
nonblocking sockets using the Mio I/O API and this crate bridges them to
Hyper’s asynchronous I/O traits.

[`MioConnector`][__link0] accepts `http` and `https` URIs, resolves host names off
Arty’s asynchronous workers, and races suitable addresses with Happy
Eyeballs. It returns the first connection that completes.

Every successful connection is a raw, unencrypted [`MioStream`][__link1]. Add TLS in
the transport layer for `https`; [`fetch_hyper`][__link2] can provide that layer.
Every outbound connection enables `TCP_NODELAY`.
[`MioConnectorOptions`][__link3] controls optional receive and send buffer sizes.
Unset buffer sizes keep the operating-system defaults.

Construct and invoke the connector on the intended Arty worker. Clones keep
the current worker attachment without moving existing registrations.
Relocating a connector via `ThreadAware` to another worker in the same
runtime switches subsequent connections to that worker’s driver. A
connected [`MioStream`][__link4] keeps its registration for its lifetime.

## Examples

```rust
use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use fetch_mio::{MioConnector, MioConnectorOptions};

fn worker_connector(context: &Context) -> Result<MioConnector, arty::runtime::Error> {
    let io = context
        .io()
        .context::<MioContext>(|| Ok(MioOptions::default()))?;
    Ok(MioConnector::new(
        io,
        context.scheduler().clone(),
        context.clock().clone(),
        MioConnectorOptions::default(),
    ))
}
```

Pass the connector and
`Spawner::new_arty(context.scheduler().clone())` to [`HyperTransportBuilder`][__link5]
to integrate it with a transport, then select the TLS backend on that
transport.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQb1xpmHQwNgLgb8ET06GbKCLQb-TpjRme4dh8b6O_8JgJCHRBhZIGCaWZldGNoX21pb2UwLjEuMA
 [__link0]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link1]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link2]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
 [__link3]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnectorOptions
 [__link4]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link5]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html
