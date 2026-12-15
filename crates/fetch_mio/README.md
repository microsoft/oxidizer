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

Provides an Arty Mio TCP connector and Hyper-compatible asynchronous stream
for the [`fetch_hyper`][__link0] transport.

[`MioConnector`][__link1] validates `http` and `https` endpoint URIs, resolves
host names off Arty’s asynchronous workers, and opens nonblocking TCP streams
through [`arty_mio`][__link2]. For host names, it interleaves resolved IPv4 and IPv6
addresses and dials them with staggered parallel attempts. A connector
returns the first successful connection.

[`MioConnector`][__link3] returns a raw, unencrypted [`MioStream`][__link4] for both `http` and
`https`. A layer above the connector, such as [`fetch_hyper`][__link5], performs TLS
negotiation. [`MioConnectorOptions`][__link6] configures receive and send buffer
sizes and `TCP_NODELAY` through [`SocketOptions`][__link7].
Every option is initially unset, so the operating system chooses the
default.

Construct and invoke a connector on its intended Arty worker. New
registrations prefer the calling worker’s driver and fall back to the
retained [`MioContext`][__link8] attachment when that worker has
no matching active driver. [`MioConnector`][__link9] implements `Clone` for Hyper’s
service model. Cloning preserves the retained context; it does not retarget
the clone or move existing registrations. The connector intentionally does
not implement `ThreadAware`, the trait for relocating values across threads.
Once connected, a [`MioStream`][__link10] remains bound to its registration for its
entire lifetime.

## Examples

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

Pass the connector and
`Spawner::new_arty(context.scheduler().clone())` to [`HyperTransportBuilder`][__link11]
to integrate it with a transport, then select the TLS backend on that
transport.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbFM6tpCqpRI4bjmn0QK3ex4Ebdk0txk4mqK0bqjfbskT1MiNhZIOCaGFydHlfbWlvZTAuMS4wgmlmZXRjaF9taW9lMC4xLjCCbWZldGNoX29wdGlvbnNlMC4yLjc
 [__link0]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
 [__link1]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link10]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link11]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html
 [__link2]: https://crates.io/crates/arty_mio/0.1.0
 [__link3]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link4]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link5]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
 [__link6]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnectorOptions
 [__link7]: https://docs.rs/fetch_options/0.2.7/fetch_options/?search=SocketOptions
 [__link8]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext
 [__link9]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
