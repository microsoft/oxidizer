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

Mio operating-system readiness integration for the Arty asynchronous runtime.

Arty observes readiness notifications and wakes tasks. The caller retains
direct ownership of each Mio [`mio::event::Source`][__link0] and performs all
I/O, framing, retries, and cancellation. This crate provides source
registration, readiness delivery, and driver lifecycle integration; it does
not provide DNS, framing, TLS, retry policy, or completion-based I/O.

## Core types

* [`MioContext`][__link1] is a cloneable, thread-aware
  [`IoContext`][__link2]. New registrations prefer the
  calling Arty worker and otherwise use the context’s retained attachment.
  Relocation changes only where later registrations attach.
* [`MioOptions`][__link3] configures context creation. It can install an
  [`observed::Sink`][__link4] for driver lifecycle and failure telemetry. The default
  sink is a no-op, and successful steady-state operations emit no telemetry.
* [`Registered`][__link5] owns a registered source, exposes its driver-scoped
  [`mio::Token`][__link6], provides shared and exclusive source access, and tracks
  read and write readiness independently.
* [`MioDriver`][__link7] is the Arty worker I/O driver constructed through
  [`arty_io_core::IoContext`][__link8].
* [`RegisterError`][__link9] represents registration failure, while
  [`RegistrationClosed`][__link10] represents closure after driver shutdown.

Register the desired [`mio::Interest`][__link11], attempt nonblocking I/O, and poll for
readiness after [`std::io::ErrorKind::WouldBlock`][__link12] before retrying. Readiness
is a progress hint: wakeups can be spurious, and retries can still observe
`WouldBlock`. Repeated notifications coalesce into at most one pending hint
per direction. Read and write waiters remain independent.

Custom [`mio::event::Source`][__link13] registration and rollback callbacks
run synchronously on the registering thread. Drop-time deregistration, when
required, runs synchronously on the dropping thread. These callbacks must
finish without waiting for progress from the owning worker, readiness
dispatch, later shutdown steps, or synchronous shutdown or drop of the same
driver. Shutdown waits for callbacks that are already in progress, closes
fresh source access, and permits at most one readiness hint recorded before
closure to be consumed per direction. The [`Registered`][__link14] value retains
source ownership until it is dropped.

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

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQborR2_k_xJd4bTcf2krrNPIcbP72Pw1UdRjkbim_eMDe2BBthYvRhcoQb1BzRJFc97pcb85x5c-fCxTUbI3SZg49o-m8bDEvZsnXGVhthZISCbGFydHlfaW9fY29yZWUwLjUuMYJoYXJ0eV9taW9lMC4xLjCCY21pb2UxLjIuNIJob2JzZXJ2ZWRmMC4zMi4w
 [__link0]: https://docs.rs/mio/1.2.4/mio/?search=event::Source
 [__link1]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioContext
 [__link10]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=RegistrationClosed
 [__link11]: https://docs.rs/mio/1.2.4/mio/?search=Interest
 [__link12]: https://doc.rust-lang.org/stable/std/?search=io::ErrorKind::WouldBlock
 [__link13]: https://docs.rs/mio/1.2.4/mio/?search=event::Source
 [__link14]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=Registered
 [__link2]: https://docs.rs/arty_io_core/0.5.1/arty_io_core/?search=IoContext
 [__link3]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioOptions
 [__link4]: https://docs.rs/observed/0.32.0/observed/?search=Sink
 [__link5]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=Registered
 [__link6]: https://docs.rs/mio/1.2.4/mio/?search=Token
 [__link7]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=MioDriver
 [__link8]: https://docs.rs/arty_io_core/0.5.1/arty_io_core/?search=IoContext
 [__link9]: https://docs.rs/arty_mio/0.1.0/arty_mio/?search=RegisterError
