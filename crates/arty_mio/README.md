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

Mio readiness integration for the Arty asynchronous runtime.

`arty_mio` lets Arty tasks use a Mio [`Source`][__link0] without
wrapping its I/O methods. The caller owns the source, attempts each I/O
operation, and waits for readiness before a retry. The crate handles source
registration and readiness delivery.

## Core types

* [`MioContext`][__link1] creates and locates a worker driver, then registers sources
  with that driver.
* [`MioOptions`][__link2] configures the context, including its telemetry
  [`Sink`][__link3].
* [`Registered`][__link4] owns a registered source and lets a task wait for read or
  write readiness.
* [`RegisterError`][__link5] reports registration failures.
  [`RegistrationClosed`][__link6] reports driver shutdown.

Register the source with the required
[`Interest`][__link7], attempt the I/O operation, and wait for the matching
readiness after [`std::io::ErrorKind::WouldBlock`][__link8]. Readiness is only a
progress hint. A retry can also return `WouldBlock`. Read and write each allow
at most one pending waiter.

Custom Mio source callbacks must not wait for progress from the associated
worker. The driver invokes registration callbacks on the registering thread
and invokes deregistration callbacks when the registration is dropped.
During shutdown, new registrations fail and existing registrations become
closed. A source borrow that already exists remains valid for its Rust
lifetime.

## Examples

```rust
use std::io;

use arty::task::Context;
use arty_mio::{MioContext, MioOptions};
use mio::Interest;
use mio::net::UdpSocket;

async fn receive(context: &Context, socket: UdpSocket) -> io::Result<()> {
    let mio = context.io().context::<MioContext>(&MioOptions::default());
    let mut registration = mio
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

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbe-2W4AHov38bH1Id8h3GTAIbKyikzjr76v0bFOe2Wh5VvNphZIGCaGFydHlfbWlvZTAuMS4w
 [__link0]: https://docs.rs/mio/latest/mio/event/trait.Source.html
 [__link1]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext
 [__link2]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioOptions
 [__link3]: https://docs.rs/observed/latest/observed/struct.Sink.html
 [__link4]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=Registered
 [__link5]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=RegisterError
 [__link6]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=RegistrationClosed
 [__link7]: https://docs.rs/mio/latest/mio/struct.Interest.html
 [__link8]: https://doc.rust-lang.org/stable/std/?search=io::ErrorKind::WouldBlock
