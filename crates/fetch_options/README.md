<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/fetch_options/logo.png" alt="Fetch Options Logo" width="96">

# Fetch Options

[![crate.io](https://img.shields.io/crates/v/fetch_options.svg)](https://crates.io/crates/fetch_options)
[![docs.rs](https://docs.rs/fetch_options/badge.svg)](https://docs.rs/fetch_options)
[![MSRV](https://img.shields.io/crates/msrv/fetch_options)](https://crates.io/crates/fetch_options)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

HTTP client transport configuration.

This crate defines connect timeouts, request filtering, connection information,
keep-alive, connection pools, idle timeouts, pool selection, connection lifetime,
HTTP versions, HTTP/2 stream limits and flow control, and socket configuration.

## Example

```rust
use std::time::Duration;

use fetch_options::{ConnectionLifetime, RequestFilter, TransportOptions};

fn configure(mut options: TransportOptions) -> TransportOptions {
    options.connect_timeout = Duration::from_secs(10);
    options.request_filter = RequestFilter::Https;
    options.connection_pool = options
        .connection_pool
        .max_connections(64)
        .connection_idle_timeout(Duration::from_secs(90))
        .connection_lifetime(ConnectionLifetime::fixed(Duration::from_secs(300)));

    options
}

let options = configure(TransportOptions::default());
```


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/fetch_options">source code</a>.
</sub>

