# health_probe ![License: MIT](https://img.shields.io/badge/license-MIT-blue) [![health_probe on crates.io](https://img.shields.io/crates/v/health_probe)](https://crates.io/crates/health_probe) [![health_probe on docs.rs](https://docs.rs/health_probe/badge.svg)](https://docs.rs/health_probe) [![Source Code Repository](https://img.shields.io/badge/Code-On%20GitHub-blue?logo=GitHub)](https://github.com/microsoft/oxidizer/tree/main/crates/health_probe) [![Rust Version: 1.95.0](https://img.shields.io/badge/rustc-1.95.0-orange.svg)](https://github.com/rust-lang/rust/releases/tag/1.95.0)

Readiness adapters for [`health`][__link0].

The TCP adapter listens on a dedicated port after it observes
[`health::Health::Healthy`][__link1].
It closes the port after it observes another state. The HTTP adapter reads a
[`health::Monitor`][__link2] for each
request. A healthy process returns status `200 OK` with the JSON body `true`. A degraded or
unhealthy process returns `503 Service Unavailable` with the JSON body `false`. Responses
contain no component details and disable caching.

## Features

* `http-readiness-tower` enables the Tower readiness service.
* `tcp-readiness-tokio` enables the Tokio TCP readiness server.

No features are enabled by default.

## HTTP usage

Create a monitor and build a Tower service. The application owns the route
and HTTP method selection.

```rust
use axum::Router;
use axum::routing::get_service;
use health::Aggregator;
use health_probe::http::readiness_tower::Builder;
use observed::Sink;

let aggregator = Aggregator::new(Sink::noop());
let monitor = aggregator.monitor();

// Create components and retain their publishers in application state.

let readiness = Builder::new(monitor).build();
let app = Router::new().route("/health/ready", get_service(readiness));
```

## TCP usage

Create a component publisher and retain it in application state. Poll the readiness server
beside the application future so an initial bind error stops the process.

```rust
use health::{Aggregator, Health};
use health_probe::tcp::readiness_tokio;
use observed::Sink;
use tick::Clock;

let aggregator = Aggregator::new(Sink::noop());
let startup = aggregator.component("startup");
let mut publisher = startup.publisher_with(Health::Unhealthy, [("phase", "starting")]);
let monitor = aggregator.monitor();

let readiness = readiness_tokio::serve(monitor, "0.0.0.0:8081".parse()?, Clock::new_tokio());

// Initialization succeeded.
publisher.publish(Health::Healthy, [("phase", "running")]);

let application = async {
    // Run the application until shutdown.
    std::future::pending::<()>().await;
};

tokio::select! {
    result = readiness => result?,
    () = application => {}
}
```


 [__link0]: https://docs.rs/process_health/latest/health/
 [__link1]: https://docs.rs/process_health/latest/health/?search=Health::Healthy
 [__link2]: https://docs.rs/process_health/latest/health/?search=Monitor
