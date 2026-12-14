<div align="center">
 <img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="Arty Mio Logo" width="96">

# Arty Mio

[![crate.io](https://img.shields.io/crates/v/arty_mio.svg)](https://crates.io/crates/arty_mio)
[![docs.rs](https://docs.rs/arty_mio/badge.svg)](https://docs.rs/arty_mio)
[![MSRV](https://img.shields.io/crates/msrv/arty_mio)](https://crates.io/crates/arty_mio)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

Mio I/O integration for the Arty runtime.

[`MioContext`][__link0] selects the Arty worker that observes a new source.
[`MioContext::register`][__link1] returns one [`Registered`][__link2] value that owns the
source. Custom [`mio::event::Source`][__link3] registration callbacks run on
the registration calling thread. If deregistration is needed, it runs on the
dropping thread. The source callbacks must finish without waiting for work
on the selected worker, later shutdown steps, or synchronous shutdown of
the same driver. Shutdown waits for these callbacks, including registration
rollback and drop-time deregistration.

[`MioContext::register`][__link4] returns [`RegisterError`][__link5] when registration fails.
[`Registered`][__link6] provides shared and exclusive source access. Read and write
readiness use separate poll methods. Readiness is a hint after an I/O
operation returns `io::ErrorKind::WouldBlock`. Shutdown closes fresh source
access, but the `Registered` owner retains the source.

## Example

```rust
use std::io;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use mio::Interest;
use mio::net::UdpSocket;

async fn receive(context: &Context, socket: UdpSocket) -> io::Result<()> {
    let io = context.io().context::<MioContext>(&MioOptions::default());
    let mut registration = io
        .register(socket, Interest::READABLE)
        .map_err(io::Error::other)?;
    // This example expects one-byte datagrams.
    let mut buffer = [0; 1];

    loop {
        match registration
            .source_mut()
            .map_err(io::Error::other)?
            .recv_from(&mut buffer)
        {
            Ok((length, _)) => {
                println!("received {length} bytes: {:?}", &buffer[..length]);
                return Ok(());
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::future::poll_fn(|context| registration.poll_read_ready(context))
                    .await
                    .map_err(io::Error::other)?;
            }
            Err(error) => return Err(error),
        }
    }
}
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/arty_mio">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQbMDshzoAiglobQ5nYtMGBCjobX3Hw_riGHlgbeL6ISkXoSLxhZIKCaGFydHlfbWlvZTAuMS4wgmNtaW9lMS4yLjQ
 [__link0]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext
 [__link1]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext::register
 [__link2]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=Registered
 [__link3]: https://docs.rs/mio/1.2.4/mio/?search=event::Source
 [__link4]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext::register
 [__link5]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=RegisterError
 [__link6]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=Registered
