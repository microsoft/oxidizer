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

Provides raw TCP connectivity on Arty for the Fetch stack.

`fetch_mio` is a private crate intended only for use by `fetch`. Usage in
other scenarios is not supported.

This crate provides multiplatform raw TCP connectivity on the Arty runtime
through `arty_mio` and exposes each connection as a Hyper asynchronous
stream. [`MioConnector`][__link0] accepts `http` and `https` URIs and connects to DNS
names or IP addresses.

Every successful connection is a raw, unencrypted [`MioStream`][__link1]. Higher
layers in `fetch` own TLS, HTTP framing, pooling, and request retry policy;
[`fetch_hyper`][__link2] provides the Hyper transport and TLS layers.

Every outbound connection enables `TCP_NODELAY`.
[`MioConnectorOptions`][__link3] controls optional receive and send buffer sizes.
Unset buffer sizes keep the operating-system defaults.

A connector supports `ThreadAware` relocation to another worker in the same
runtime. Each socket remains registered with the Mio driver to which its
[`MioConnector`][__link4] was bound when it registered the socket. Moving the
connector without relocation does not rebind it, and moving an
[`MioStream`][__link5] value does not migrate the socket registration. Relocating the
connector through `ThreadAware::relocate` rebinds it for future connections.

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

Configure [`HyperTransportBuilder`][__link6] with the connector and
`Spawner::new_arty(context.scheduler().clone())`, then call
`.build(tls_backend)` to select the TLS backend and create the transport.
See the [`fetch_mio_http_loopback` example][__link7] for a complete setup.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbhANtZ8Pn7Iobv2mYe9O4swUbYBnnJrmW9Lkb2xXKLv091ClhZIGCaWZldGNoX21pb2UwLjEuMA
 [__link0]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link1]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link2]: https://docs.rs/fetch_hyper/latest/fetch_hyper/
 [__link3]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnectorOptions
 [__link4]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioConnector
 [__link5]: https://docs.rs/fetch_mio/0.1.0/fetch_mio/?search=MioStream
 [__link6]: https://docs.rs/fetch_hyper/latest/fetch_hyper/struct.HyperTransportBuilder.html
 [__link7]: https://github.com/microsoft/oxidizer/blob/main/crates/fetch_mio/examples/fetch_mio_http_loopback.rs
